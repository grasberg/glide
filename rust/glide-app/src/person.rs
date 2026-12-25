//! What the person is doing while Glide works. They always go first.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What the person does in Glide while it works. The window and the microphone
/// tell, and Glide waits instead of working over them.
#[derive(Default)]
pub struct Person {
    /// They are writing in the bar.
    pub writing: AtomicBool,
    /// They hold the shortcut to talk.
    pub shortcut: AtomicBool,
    /// They wrote something that the running steps haven't read.
    pub new_words: AtomicBool,
    /// The current task has done something on the desktop.
    pub acted: AtomicBool,
    pub voice: Voice,
    pub question: Question,
    /// What Glide opened before a live AI asked for it.
    opened_early: Mutex<Option<OpenedEarly>>,
}

struct OpenedEarly {
    name: String,
    window: u64,
    at: Instant,
}

/// The same app or page, however it's written: “Anteckningar” and “notepad”, or
/// “svt.se” and “https://www.svt.se/”.
pub fn is_same_app(one: &str, other: &str) -> bool {
    plain_name(one) == plain_name(other)
}

fn plain_name(name: &str) -> String {
    match glide_core::open::web_address(name) {
        Some(address) => {
            let rest = address.trim_start_matches("https://");
            rest.strip_prefix("www.").unwrap_or(rest).trim_end_matches('/').to_lowercase()
        }
        None => glide_core::commands::map_app_name_pub(name),
    }
}

impl Person {
    /// So long an app that was opened early may be what the AI asks for.
    const LATELY: Duration = Duration::from_secs(20);

    pub fn opened(&self, name: &str, window: u64) {
        *self.opened_early.lock().unwrap() =
            Some(OpenedEarly { name: plain_name(name), window, at: Instant::now() });
    }

    /// The window to use when the live AI opens the same thing. Works once.
    pub fn take_opened(&self, name: &str) -> Option<u64> {
        let name = plain_name(name);
        self.opened_early
            .lock()
            .unwrap()
            .take_if(|early| early.name == name)
            .filter(|early| early.at.elapsed() < Self::LATELY)
            .map(|early| early.window)
    }

    /// Whether this is what was opened early.
    pub fn has_opened_this(&self, name: &str) -> bool {
        let early = self.opened_early.lock().unwrap();
        early.as_ref().is_some_and(|early| early.name == plain_name(name) && early.at.elapsed() < Self::LATELY)
    }

    /// The window that was opened early, as long as the AI hasn't asked for it.
    pub fn has_opened(&self) -> Option<u64> {
        self.opened_early.lock().unwrap().as_ref().filter(|early| early.at.elapsed() < Self::LATELY).map(|early| early.window)
    }

    /// They write to Glide or hold the shortcut.
    pub fn busy(&self) -> bool {
        self.writing.load(Ordering::SeqCst) || self.shortcut.load(Ordering::SeqCst)
    }
}

/// Whether a question is up. A voice can say no to it, but never yes (ASK-1).
#[derive(Default)]
pub struct Question(AtomicU8);

impl Question {
    const NONE: u8 = 0;
    const UP: u8 = 1;
    const NO: u8 = 2;

    pub fn comes_up(&self) {
        self.0.store(Self::UP, Ordering::SeqCst);
    }

    pub fn goes(&self) {
        self.0.store(Self::NONE, Ordering::SeqCst);
    }

    pub fn is_up(&self) -> bool {
        self.0.load(Ordering::SeqCst) == Self::UP
    }

    pub fn no(&self) {
        let _ = self.0.compare_exchange(Self::UP, Self::NO, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Whether someone is talking to Glide, before Google has put it into words. The
/// words come about a second after the last one is said, and by then two more
/// clicks could be done.
#[derive(Default)]
pub struct Voice(Mutex<Talk>);

#[derive(Default)]
struct Talk {
    /// Goes up each time they begin to say something, and when they write.
    times: u64,
    /// What it was when Google last put something into words.
    worded: u64,
    talking: bool,
    /// When they last began, and when they last stopped.
    began: Option<Instant>,
    ended: Option<Instant>,
    /// The same for the last sound that may lead to something. Someone may cough, or hear a
    /// message in another app, while the AI writes a letter.
    last_ended: Option<Instant>,
    /// Google tells when it hears someone, and has heard this one. Either it has told so, or it
    /// still heard the one before when this one began.
    google_tells: bool,
    known: bool,
    told: bool,
    /// It still hears them, or when it heard that they had stopped. The microphone takes a short
    /// pause for the end, and Google waits twice as long.
    google_hears: bool,
    google_heard: Option<Instant>,
    /// When Google heard the end of the one before this, if its words hadn't come when this one began.
    before: Option<Instant>,
    /// When the microphone was turned off. Google may never tell the end of what it heard then.
    off: Option<Instant>,
    /// When they last wrote something.
    wrote: Option<Instant>,
    /// Nobody waits for the words any more: they have come, or it was only a sound.
    settled: bool,
    /// How many times in a row it was only a sound.
    sounds: u32,
}

impl Talk {
    fn is_a_voice(&mut self) {
        self.known = true;
        self.last_ended = self.ended.or(self.last_ended);
    }

    /// What Google tells now isn't about this one yet.
    fn has_just_begun(&self, now: Instant) -> bool {
        self.talking && self.began.is_some_and(|at| now - at < Voice::TOO_SOON)
    }
}

impl Voice {
    /// No AI has asked for anything sooner than this after the last sound. Until then, it's because
    /// of something older.
    const AN_ANSWER_TAKES: Duration = Duration::from_millis(500);
    /// How long Google may take to put it into words.
    const FOR_WORDS: Duration = Duration::from_millis(1600);
    /// Nobody holds Glide still for longer than this. It may be a TV.
    const LONGEST: Duration = Duration::from_secs(8);
    /// Google asks for nothing because of what someone says before they have stopped. What the
    /// microphone has heard for longer than this when it does isn't a voice, unless Google
    /// has heard it, too.
    const TOO_LATE: Duration = Duration::from_millis(1000);
    /// Two sounds so close together are the same sentence.
    const ONE_SENTENCE: Duration = Duration::from_millis(1500);
    /// Google can't have put a voice into words, or heard the end of it, sooner than this after it began.
    const TOO_SOON: Duration = Duration::from_millis(800);
    /// A cough is over sooner than this.
    const A_COUGH: Duration = Duration::from_millis(700);
    /// So long what someone has said is kept, for a line that breaks.
    const KEPT: Duration = Duration::from_secs(10);

    fn begins_locked(talk: &mut Talk, now: Instant) {
        if !talk.talking {
            *talk = Talk {
                times: talk.times + 1,
                worded: talk.worded,
                talking: true,
                began: Some(now),
                ended: None,
                last_ended: talk.last_ended,
                google_tells: talk.google_tells,
                known: talk.google_hears,
                told: false,
                google_hears: talk.google_hears,
                google_heard: None,
                before: talk.google_heard.filter(|_| talk.worded < talk.times),
                off: None,
                wrote: talk.wrote,
                settled: false,
                // Nothing came of the last one, and here is another. It may be a dog.
                sounds: talk.sounds + u32::from(!talk.settled && !talk.known && talk.ended.is_some()),
            };
        }
    }

    fn ends_locked(talk: &mut Talk, now: Instant) {
        if std::mem::take(&mut talk.talking) {
            talk.ended = Some(now);
            // Without that, the call may come before the words that led to it.
            if talk.known || !talk.google_tells {
                talk.last_ended = Some(now);
            }
        }
    }

    fn has_words_for_locked(talk: &Talk, now: Instant) -> u64 {
        // A voice that has only just begun is something else, such as a cough. So is one that goes on, or
        // has just ended, when there are words to come for the one before it.
        let are_late = talk.before.is_some_and(|at| now - at < Self::FOR_WORDS);
        let goes_on = talk.talking || talk.ended.is_some_and(|at| now - at < Self::AN_ANSWER_TAKES);
        talk.times - u64::from(talk.has_just_begun(now) || (goes_on && are_late))
    }

    pub fn begins(&self, now: Instant) {
        let mut talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::begins_locked(&mut talk, now);
    }

    pub fn ends(&self, now: Instant) {
        let mut talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::ends_locked(&mut talk, now);
    }

    /// Google has heard a voice too. That counts even if the microphone didn't
    /// find it loud enough.
    pub fn google_hears(&self, now: Instant) {
        let mut talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        talk.sounds = 0;
        let lately = talk.ended.max(talk.began).is_some_and(|at| now - at < Self::ONE_SENTENCE);
        // What has gone on for longer is music or the like, and this is someone else.
        // When the words have come, or Google has heard the end, this is something more.
        let same = lately && !talk.settled && talk.google_heard.is_none();
        talk.talking &= same;
        if !same {
            Self::begins_locked(&mut talk, now);
        }
        (talk.google_tells, talk.told, talk.google_hears, talk.google_heard) = (true, true, true, None);
        talk.is_a_voice();
    }

    /// Google hears that they have stopped. It waits for a second or so first, and they may have gone on
    /// since then. That is something new for it, too.
    pub fn google_heard(&self, now: Instant) {
        let mut talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        talk.google_hears = false;
        if talk.has_just_begun(now) && !talk.told {
            talk.known = false;
            talk.before = (talk.worded + 1 < talk.times).then_some(now);
        } else {
            talk.google_heard = Some(now);
            Self::ends_locked(&mut talk, now);
        }
    }

    /// The line has broken, so Google won't tell when they stop.
    pub fn google_is_gone(&self) {
        self.0.lock().unwrap().google_hears = false;
    }

    /// The person wrote something, or something else makes all that came before old.
    pub fn wrote(&self) {
        let mut talk = self.0.lock().unwrap();
        talk.times += 1;
        talk.settled = true;
        talk.wrote = Some(Instant::now());
    }

    /// Whether they wrote something just now, right after the last thing they said. Words that come are
    /// from before that, then.
    pub fn is_older_than_what_they_wrote(&self, now: Instant) -> bool {
        const LATELY: Duration = Duration::from_secs(3);
        let talk = self.0.lock().unwrap();
        let after = talk.ended.zip(talk.wrote).is_some_and(|(ended, wrote)| wrote > ended && wrote - ended < LATELY && now - wrote < LATELY);
        !talk.talking && after
    }

    /// The microphone is off. The words for the last thing they said may be on their way, and hold
    /// the steps still as usual.
    pub fn hears_no_more(&self, now: Instant) {
        let mut talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::ends_locked(&mut talk, now);
        talk.off = Some(now);
    }

    /// Since when the microphone is off, if they haven't said anything after that.
    pub fn off_since(&self) -> Option<Instant> {
        self.0.lock().unwrap().off
    }

    /// The conversation is over.
    pub fn silence(&self) {
        let mut talk = self.0.lock().unwrap();
        *talk = Talk { times: talk.times, settled: true, ..Default::default() };
    }

    /// When the person last stopped talking, as far as Google has heard them.
    pub fn last_ended(&self) -> Option<Instant> {
        self.0.lock().unwrap().last_ended
    }

    /// Goes up with everything new the person says or writes.
    pub fn times(&self) -> u64 {
        self.0.lock().unwrap().times
    }

    /// The number to compare with later, for something that is asked for now.
    /// What the person has just begun to say isn't part of what it's about. A long sentence
    /// isn't either: the AI goes on in the middle of it when it gets to know what came of a step.
    /// It's only over when Google says so, and what is asked for because of it comes after that.
    pub fn heard(&self, now: Instant) -> u64 {
        let talk = self.0.lock().unwrap();
        let is_off = talk.off.is_some_and(|at| now - at > Self::AN_ANSWER_TAKES);
        let goes_on = talk.google_hears && !talk.settled && !is_off;
        let too_late = if goes_on { Self::LONGEST } else { Self::TOO_LATE };
        let is_new = (talk.talking || goes_on) && talk.began.is_some_and(|at| now - at < too_late);
        talk.times - u64::from(is_new)
    }

    /// Which of the things that they have said Google has put into words, when some come now.
    pub fn has_words_for(&self, now: Instant) -> u64 {
        let talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Self::has_words_for_locked(&talk, now)
    }

    /// The words have come. Returns whether they are newer than something asked for
    /// at `asked`, when `heard` was the number. The words that led to it usually
    /// come right after it.
    pub fn words_came(&self, heard: u64, asked: Instant, now: Instant) -> bool {
        let mut talk = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let times = Self::has_words_for_locked(&talk, now);
        talk.sounds = 0;
        if times == talk.times {
            talk.settled = true;
            talk.is_a_voice();
        }
        talk.worded = talk.worded.max(times);
        talk.worded > heard || now - asked > Duration::from_millis(2500)
    }

    /// The same for something else that waits, when the words have been counted.
    pub fn are_newer(&self, heard: u64, asked: Instant, now: Instant) -> bool {
        self.has_new_words(heard) || now - asked > Duration::from_millis(2500)
    }

    /// Since when someone has been talking, or has said something that Google hasn't put
    /// into words yet.
    pub fn talks_since(&self, now: Instant) -> Option<Instant> {
        let talk = self.0.lock().unwrap();
        let waits = talk.talking || talk.ended.is_some_and(|at| now - at < Self::FOR_WORDS);
        talk.began.filter(|at| waits && !talk.settled && now - *at < Self::LONGEST)
    }

    /// Since when someone talks. Nothing when they have stopped.
    pub fn talking_since(&self) -> Option<Instant> {
        let talk = self.0.lock().unwrap();
        talk.began.filter(|_| talk.talking)
    }

    /// Whether someone has been talking for longer than a cough lasts.
    pub fn is_a_sentence(&self, now: Instant) -> bool {
        let talk = self.0.lock().unwrap();
        talk.talking && talk.began.is_some_and(|at| now - at >= Self::A_COUGH)
    }

    /// When the last voice that Google heard ended, if no words have come of it. It was most
    /// likely a cough.
    pub fn only_a_sound(&self) -> Option<Instant> {
        let talk = self.0.lock().unwrap();
        talk.google_heard.filter(|_| talk.known && !talk.talking && talk.worded < talk.times)
    }

    /// Since when nothing that someone has said has been put into words. If the line has
    /// broken since then, nobody has heard it.
    pub fn unheard_since(&self, now: Instant) -> Option<Instant> {
        let talk = self.0.lock().unwrap();
        talk.began.filter(|at| !talk.settled && now - *at < Self::KEPT)
    }

    /// What `times` was when Google last put something into words.
    pub fn worded(&self) -> u64 {
        self.0.lock().unwrap().worded
    }

    /// Whether something that the AI asked for `since` may be for what someone is saying, or has just said.
    /// Then its words come a moment after it.
    pub fn may_get_words(&self, since: Instant, now: Instant) -> bool {
        let talk = self.0.lock().unwrap();
        let hears = talk.off.is_none() && (talk.talking || talk.google_hears);
        // Over music, nobody can tell that they have begun to say something. And it may be a TV, and then
        // no words ever come.
        let most = if hears && !talk.settled { Self::LONGEST } else { Self::FOR_WORDS };
        (hears || !talk.settled) && now - since < most
    }

    /// Whether words have come for something said after `heard`.
    pub fn has_new_words(&self, heard: u64) -> bool {
        self.0.lock().unwrap().worded > heard
    }

    /// Whether to hold still: someone has begun to say something since `heard`, and
    /// the words haven't come yet.
    pub fn holds(&self, heard: u64, now: Instant) -> bool {
        let mut talk = self.0.lock().unwrap();
        // Music or a dog. From then on only Google can tell that it's a voice.
        if talk.times <= heard || talk.settled || talk.sounds >= 2 {
            return false;
        }
        let too_long = talk.began.is_some_and(|at| now - at > Self::LONGEST);
        let waits = talk.talking || talk.ended.is_some_and(|at| now - at < Self::FOR_WORDS);
        if waits && !too_long {
            return true;
        }
        talk.settled = true;
        talk.sounds += 1;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_opened_early_is_used_once() {
        let person = Person::default();
        person.opened("anteckningar", 7);
        assert_eq!(person.take_opened("chrome"), None);
        assert_eq!(person.take_opened("notepad"), Some(7), "the same app in English");
        assert_eq!(person.take_opened("notepad"), None);
        person.opened("svt.se", 8);
        assert_eq!(person.take_opened("https://www.svt.se/"), Some(8));
    }

    #[test]
    fn a_command_never_cancels_itself() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        // “Klicka på Spara … och stäng”, with a pause in it.
        voice.begins(at(0));
        voice.ends(at(900));
        voice.begins(at(1300));
        voice.ends(at(2100));
        // Google asks for the steps, and then sends the words that led to them.
        let heard = voice.heard(at(2600));
        assert!(!voice.holds(heard, at(2600)));
        assert!(!voice.words_came(heard, at(2600), at(2700)));
        assert!(!voice.has_new_words(heard), "what it led to stays on the screen");
        // Something new.
        voice.begins(at(4000));
        assert!(voice.holds(heard, at(4000)), "“nej, till Johan”");
        voice.ends(at(4800));
        assert!(voice.holds(heard, at(5900)), "the words are on their way");
        assert!(!voice.has_new_words(heard));
        assert!(voice.words_came(heard, at(2600), at(6000)));
        assert!(voice.has_new_words(heard));
        assert!(!voice.holds(heard, at(6000)));
    }

    /// A cough cuts off the AI, but only when Google takes it for a voice.
    #[test]
    fn a_cough_is_known_by_the_words_that_never_come() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        voice.begins(at(0));
        voice.ends(at(300));
        assert_eq!(voice.only_a_sound(), None);
        voice.google_hears(at(5000));
        assert_eq!(voice.only_a_sound(), None, "it isn't over yet");
        voice.google_heard(at(5400));
        assert_eq!(voice.only_a_sound(), Some(at(5400)));
        voice.words_came(0, at(5000), at(6400));
        assert_eq!(voice.only_a_sound(), None);

        // Two in a row are one for Google, and end when it says so.
        let voice = Voice::default();
        voice.begins(at(0));
        voice.google_hears(at(300));
        for (began, ended) in [(0, 700), (900, 1500)] {
            voice.begins(at(began));
            voice.ends(at(ended));
            assert_eq!(voice.only_a_sound(), None);
        }
        voice.google_heard(at(2100));
        assert_eq!(voice.only_a_sound(), Some(at(2100)));
    }

    /// They make a pause of about a second, and go on just before Google tells that the first sentence is over.
    /// Neither that nor its words are about what they say now.
    #[test]
    fn what_google_tells_late_is_about_the_sentence_before() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // Google has the words as it hears the end, or up to a second later.
        for words in [1300, 1500, 2200] {
            let voice = Voice::default();
            voice.begins(at(0));
            voice.google_hears(at(300));
            voice.ends(at(700));
            voice.begins(at(1100));
            if words == 1300 {
                voice.words_came(0, at(1300), at(1300));
            }
            voice.google_heard(at(1301));
            let heard = voice.heard(at(1350));
            assert_eq!(heard, 1, "what the AI asks for now is for the first sentence");
            assert!(voice.holds(heard, at(1350)));
            voice.google_hears(at(1450));
            if words != 1300 {
                // They may come in pieces.
                voice.words_came(1, at(1350), at(words));
                voice.words_came(1, at(1350), at(words + 200));
            }
            assert_eq!((voice.times(), voice.worded()), (2, 1), "words at {words}");
            // They go on for a while.
            assert!(voice.holds(heard, at(4500)) && voice.talking_since() == Some(at(1100)));
            voice.ends(at(5000));
            assert!(voice.words_came(heard, at(1350), at(5600)));
            voice.google_heard(at(5601));
            assert_eq!((voice.times(), voice.worded(), voice.heard(at(5700))), (2, 2, 2));
        }
        // The microphone doesn't hear someone who talks softly, but Google does. That is a new sentence, too.
        let voice = Voice::default();
        voice.begins(at(0));
        voice.google_hears(at(300));
        voice.ends(at(700));
        voice.google_heard(at(1300));
        voice.google_hears(at(1600));
        voice.words_came(1, at(1350), at(1700));
        assert_eq!((voice.times(), voice.worded()), (2, 1));
        voice.words_came(1, at(1350), at(3000));
        voice.google_heard(at(3001));
        assert_eq!((voice.times(), voice.worded(), voice.talking_since()), (2, 2, None));
    }

    #[test]
    fn steps_asked_for_while_someone_goes_on_talking_wait() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        voice.begins(at(0));
        voice.ends(at(800));
        voice.begins(at(1500));
        let heard = voice.heard(at(1700));
        assert!(voice.holds(heard, at(1700)));
        // “Nej, vänta, klicka på Avbryt i stället”, when the AI had just got to know what came of a
        // step. It goes on from that without waiting for the end of the sentence.
        let long = Voice::default();
        long.begins(at(0));
        long.google_hears(at(200));
        let heard = long.heard(at(1500));
        assert!(long.holds(heard, at(1500)) && long.holds(heard, at(3000)));
        long.ends(at(3200));
        assert!(long.words_came(heard, at(1500), at(3900)), "and then it was for something older");
        // The same with a pause in it, which is too short to be the end for Google.
        let pause = Voice::default();
        pause.begins(at(0));
        pause.google_hears(at(300));
        pause.ends(at(1300));
        pause.begins(at(1600));
        let heard = pause.heard(at(2800));
        assert!(pause.holds(heard, at(2800)));
        // The last word has been said, and Google hasn't noticed that yet.
        pause.ends(at(4000));
        let heard = pause.heard(at(4500));
        assert!(pause.holds(heard, at(4500)));
        pause.words_came(0, at(4500), at(4900));
        pause.google_heard(at(4900));
        assert_eq!(pause.heard(at(5000)), pause.times(), "that is because of what they said");
        // Every pause is short, and none of it is a dog.
        let slow = Voice::default();
        for n in 0..5 {
            slow.begins(at(n * 1300));
            if n == 0 {
                slow.google_hears(at(100));
            }
            assert!(slow.holds(0, at(n * 1300 + 300)), "part {n}");
            slow.ends(at(n * 1300 + 800));
        }
        // When Google has heard the end, or the line has broken, only a new voice counts.
        for over in [Voice::google_heard as fn(&Voice, Instant), |voice, _| voice.google_is_gone()] {
            let voice = Voice::default();
            voice.google_hears(at(0));
            over(&voice, at(1000));
            voice.ends(at(1000));
            voice.begins(at(3000));
            assert!(!voice.holds(voice.heard(at(4100)), at(4100)));
        }
        // Some of the words have come, and the room is noisy. What is asked for then is because of
        // them, and the rest of them end nothing.
        let noisy = Voice::default();
        noisy.begins(at(0));
        noisy.google_hears(at(200));
        noisy.words_came(0, at(0), at(2000));
        let heard = noisy.heard(at(2100));
        assert!(!noisy.holds(heard, at(2100)) && !noisy.words_came(heard, at(2100), at(2200)));
        // A TV has been on all the time, and Google asks for steps anyway.
        let tv = Voice::default();
        tv.begins(at(0));
        let heard = tv.heard(at(5000));
        assert!(!tv.holds(heard, at(5000)));
        assert!(!tv.words_came(heard, at(5000), at(5100)));
    }

    /// Music plays all the time, and then someone says something.
    #[test]
    fn a_voice_is_heard_over_music() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        voice.begins(at(0));
        let heard = voice.heard(at(60_000));
        assert!(!voice.holds(heard, at(60_000)));
        voice.google_hears(at(60_500));
        assert!(voice.holds(heard, at(60_500)), "“nej, inte den”");
        assert!(voice.words_came(heard, at(60_000), at(62_000)));
    }

    /// “Öppna Spotify och spela …”. The music begins, and a few seconds later someone says
    /// “nej, inte den”.
    #[test]
    fn a_voice_is_heard_over_music_that_has_just_begun() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        for since in [2000, 4000, 6000, 9000] {
            let voice = Voice::default();
            voice.begins(at(0));
            // The AI asks for its next step, and a second later Google hears someone.
            let heard = voice.heard(at(since));
            voice.google_hears(at(since + 1000));
            assert!(voice.holds(heard, at(since + 1000)), "{since} ms after the music began");
        }
    }

    /// Someone who talks so quietly that only Google hears it corrects themselves at once.
    #[test]
    fn a_quiet_voice_that_says_something_more_is_heard() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        voice.google_hears(at(0));
        voice.google_heard(at(1800));
        let heard = voice.heard(at(2000));
        assert!(!voice.words_came(heard, at(2000), at(2100)));
        voice.google_hears(at(2900));
        assert!(voice.holds(heard, at(2900)), "“nej, inte den”");
    }

    /// Google sends the words just after the steps they led to, and in between someone
    /// coughs.
    #[test]
    fn a_cough_doesnt_make_the_words_before_it_new() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        voice.begins(at(0));
        voice.ends(at(900));
        assert_eq!(voice.talks_since(at(500)), Some(at(0)));
        assert_eq!(voice.talks_since(at(1500)), Some(at(0)), "the words are on their way");
        let heard = voice.heard(at(2600));
        assert_eq!(voice.talks_since(at(2600)), None);
        voice.begins(at(2650));
        assert!(!voice.words_came(heard, at(2600), at(2700)));
        assert!(voice.holds(heard, at(2700)), "it may be a word");
        assert_eq!(voice.talks_since(at(2700)), Some(at(2650)));
        voice.ends(at(2900));
        assert!(!voice.holds(heard, at(4600)), "it was only a cough");
        assert_eq!(voice.talks_since(at(4600)), None);
    }

    #[test]
    fn a_sound_holds_glide_only_for_a_moment() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let voice = Voice::default();
        for n in 0..2 {
            voice.begins(at(n * 10_000));
            voice.ends(at(n * 10_000 + 500));
            assert!(voice.holds(n, at(n * 10_000 + 600)));
            assert!(!voice.holds(n, at(n * 10_000 + 2_200)), "no words came");
        }
        voice.begins(at(30_000));
        assert!(!voice.holds(2, at(30_000)), "it keeps making sounds");
        voice.google_hears(at(30_100));
        assert!(voice.holds(2, at(30_100)), "but Google hears a voice");
        // Something that never ends is let be.
        assert!(!voice.holds(2, at(39_000)));
        // So is a dog that barks once a second, before it's clear that no words come of it.
        let dog = Voice::default();
        for n in 0..3 {
            dog.begins(at(n * 1100));
            assert_eq!(dog.holds(0, at(n * 1100 + 300)), n < 2);
            dog.ends(at(n * 1100 + 600));
        }
        // Someone who talks quietly is only heard by Google.
        let quiet = Voice::default();
        quiet.google_hears(at(0));
        assert!(quiet.holds(0, at(100)));
        assert_eq!(quiet.times(), 1);
        quiet.silence();
        assert!(!quiet.holds(0, at(200)));
    }
}
