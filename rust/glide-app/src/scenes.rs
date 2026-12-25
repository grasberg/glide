//! What becomes of the AI's steps on a made-up PC, where windows come up late, boxes
//! are ticked, and a person coughs, types and clicks in the middle of it all.

use crate::config::{AppConfig, ReviewMode};
use crate::desktop::Desktop;
use crate::executor::UiEvent;
use crate::live::View;
use crate::made_up::{another_row, found, in_grey, that_is, Window, World};
use crate::overlay::OverlayHandle;
use crate::servers::{Answer, FoundControl, How, Pane, UiaClient};
use crate::steps::{Desk, Effect, Ended, Group, HeldBack, Look, Origin, Outcome, Ui};
use glide_core::look::Area;
use glide_core::validate::Step;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Scene {
    _rt: tokio::runtime::Runtime,
    pc: Desktop,
    desk: Desk,
    cfg: AppConfig,
    /// What the bar has said.
    bar: Arc<Mutex<Vec<String>>>,
    /// The questions the person got, with the steps in them.
    asked: Arc<Mutex<Vec<String>>>,
}

impl Scene {
    /// A PC with a letter on screen 1 and a chat on screen 2. The person says yes to
    /// everything, when they are asked.
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let pc = Desktop::default();
        let (tell, told) = std::sync::mpsc::channel();
        let (bar, asked) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let (writes, asks) = (bar.clone(), asked.clone());
        std::thread::spawn(move || {
            for event in told {
                match event {
                    UiEvent::Status { text, .. } => writes.lock().unwrap().push(text),
                    UiEvent::ApprovalNeeded(prompt) => {
                        let items: Vec<String> = prompt.items.into_iter().map(|i| i.summary).collect();
                        asks.lock().unwrap().push(format!("{}: {}", prompt.reason, items.join(", ")));
                        let _ = prompt.reply.send(true);
                    }
                    _ => {}
                }
            }
        });
        let desk = Desk {
            rt: rt.handle().clone(),
            uia: Arc::new(tokio::sync::Mutex::new(UiaClient::new(&pc))),
            pc: pc.clone(),
            overlay: OverlayHandle::spawn(false),
            last_target: Arc::default(),
            screen: Arc::default(),
            cancel: Arc::default(),
            person: Arc::default(),
            unwritten: Arc::default(),
            ui: Ui::new(tell, Arc::new(|| {})),
        };
        let cfg = AppConfig { allow_all: true, ..Default::default() };
        Self { _rt: rt, pc, desk, cfg, bar, asked }
    }

    /// Someone who hasn't turned on Allow everything.
    fn careful() -> Self {
        let mut scene = Self::new();
        scene.cfg = AppConfig { allow_all: false, review: ReviewMode::Matters, ..Default::default() };
        scene
    }

    /// What input leads to.
    fn leads_to(&self, what: impl FnMut(&mut World, &str) + Send + 'static) {
        self.pc.world().leads_to = Some(Box::new(what));
    }

    /// What the search finds for some words, at a place or anywhere.
    fn finds(&self, what: impl FnMut(&str, Option<(i32, i32)>, bool) -> Answer + Send + 'static) {
        self.pc.world().finds = Some(Box::new(what));
    }

    /// The screen as the AI sees it now.
    fn seen(&self, screen: usize) -> View {
        View::take(&self.pc, screen, false, self.pc.active_window()).unwrap()
    }

    /// Both screens, where screen 1 is in use.
    fn seen_both(&self) -> View {
        View::take(&self.pc, 0, true, self.pc.active_window()).unwrap()
    }

    fn group(&self, steps: Vec<Step>) -> Group {
        Group { seen: Some(self.seen(0)), heard: Default::default(), ..Group::of(Origin::Model, steps) }
    }

    fn does(&self, steps: Vec<Step>) -> Outcome {
        self.carries_out(self.group(steps))
    }

    fn carries_out(&self, group: Group) -> Outcome {
        self.desk.carry_out(&self.cfg, &group).unwrap_or_else(|why| panic!("{why:?}"))
    }

    fn did(&self) -> Vec<String> {
        self.pc.world().did.clone()
    }

    /// Whether the bar has said it. That may take a moment to get there.
    fn bar_says(&self, words: &str) -> bool {
        let began = Instant::now();
        loop {
            let said = self.bar.lock().unwrap().iter().any(|said| said.contains(words));
            if said || began.elapsed() > Duration::from_secs(5) {
                return said;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn typed(&self, window: u64) -> String {
        self.pc.world().typed.get(&window).cloned().unwrap_or_default()
    }
}

fn window(id: u64, app: &'static str, screen: usize) -> Window {
    Window { id, app, pid: 1000 + id as u32, screen, field: Some(("text", true)) }
}

/// A click on something at a place in thousandths of the screen.
fn click(target: &str, x: f64, y: f64) -> Step {
    let target = Some(target.to_string()).filter(|t| !t.is_empty());
    Step { action: "click".into(), target, x: Some(x), y: Some(y), effect: Some("none".into()), ..Default::default() }
}

fn with_place(action: &str, x: f64, y: f64) -> Step {
    Step { action: action.into(), ..click("", x, y) }
}

fn with(action: &str, text: &str) -> Step {
    Step { action: action.into(), text: Some(text.into()), effect: Some("none".into()), ..Default::default() }
}

fn press(keys: &str) -> Step {
    with("press", keys)
}

fn write(text: &str) -> Step {
    with("type", text)
}

fn drag(from: (&str, f64, f64), to: (&str, f64, f64)) -> Step {
    Step { action: "drag".into(), to_target: Some(to.0.into()), to_x: Some(to.1), to_y: Some(to.2), ..click(from.0, from.1, from.2) }
}

fn nothing() -> Answer {
    Answer::default()
}

fn several(n: usize) -> Answer {
    Answer { several: n, ..Default::default() }
}

fn scroll(dy: f64) -> Step {
    Step { action: "scroll".into(), dy: Some(dy), effect: Some("none".into()), ..Default::default() }
}

const LETTER: &str = "Hej Anna!\nVi ses på fredag klockan tre, om det passar dig. Hälsa familjen så gott.";

// ------------------------------------------------------------ which screen

#[test]
fn a_window_that_comes_up_on_the_other_screen_is_shown() {
    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(300, |w| w.bring(window(300, "browser.exe", 1))));
    let outcome = scene.does(vec![click("Läs mer", 500.0, 500.0)]);
    let heard = outcome.for_ai();
    assert_eq!(outcome.screen, 1, "{heard}");
    assert!(heard.contains("in use is on screen 2") && !heard.contains("Nothing on the screen changed"), "{heard}");

    // A slow one comes up after the group. The next group notices, whatever it does.
    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(1600, |w| w.bring(window(300, "browser.exe", 1))));
    let seen = scene.seen(0);
    assert_eq!(scene.does(vec![click("Läs mer", 500.0, 500.0)]).screen, 0);
    std::thread::sleep(Duration::from_millis(900));
    let wait = Step { seconds: Some(1), ..with("wait", "") };
    let outcome = scene.carries_out(Group { seen: Some(seen), ..scene.group(vec![Step { text: None, ..wait }]) });
    assert_eq!(outcome.screen, 1, "{}", outcome.for_ai());
}

/// A step on one of the screens, for an AI that sees them all.
fn on(screen: i32, step: Step) -> Step {
    Step { screen: Some(screen), ..step }
}

/// The AI has seen all screens, so it needs no new picture to go on at another one.
#[test]
fn a_call_can_be_about_several_screens() {
    let scene = Scene::new();
    let steps = vec![
        on(1, click("Kopiera", 500.0, 500.0)), on(2, click("Svara", 500.0, 500.0)), on(2, write("Hej")),
        on(1, click("Spara", 250.0, 250.0)),
    ];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(outcome.done.len(), 4, "{}", outcome.for_ai());
    assert_eq!(scene.did(), ["click 1280,720", "click 3520,635", "type Hej", "click 640,360"]);
    assert_eq!((scene.typed(200).as_str(), outcome.used.as_slice()), ("Hej", &[0, 1, 0][..]));

    // What looks different now is only about the screen that it's on.
    let scene = Scene::new();
    let seen = scene.seen_both();
    scene.pc.world().paint(1, [900, 500, 100, 100], 30);
    let nameless = |screen: i32| on(screen, click("", 500.0, 500.0));
    let outcome = scene.carries_out(Group { seen: Some(seen), ..scene.group(vec![nameless(1), nameless(2)]) });
    let heard = outcome.for_ai();
    assert!(heard.contains("the screen has changed there since the picture you had"), "{heard}");
    assert_eq!(scene.did(), ["click 1280,720"]);
}

/// The person writes a letter on screen 1. What is meant for the chat on screen 2 must never end up in it.
#[test]
fn keys_for_another_screen_wait_until_something_there_is_clicked() {
    for step in [write("Vi ses"), press("enter")] {
        let scene = Scene::new();
        let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![on(2, step)]) });
        let heard = outcome.for_ai();
        assert!(heard.contains("the keyboard is in a window on screen 1") && heard.contains("on screen 2, click where it should go first"), "{heard}");
        assert!(scene.did().is_empty() && outcome.failed, "{:?}", scene.did());
    }
    // Something in the call has put the keyboard somewhere, and that is what it's for, whatever it says.
    let scene = Scene::new();
    let steps = vec![on(2, click("Skriv här", 500.0, 500.0)), on(1, write("Vi ses")), on(1, press("enter"))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!((scene.typed(200).as_str(), scene.typed(100).as_str()), ("Vi ses", ""), "{}", outcome.for_ai());
    // And so it is with what it says about the window in use, or not at all.
    // Some keys are for Windows itself, wherever the keyboard is.
    for step in [on(1, write("Vi ses")), write("Vi ses"), on(2, press("volumeup")), on(2, press("meta")), on(2, press("alt+tab"))] {
        let scene = Scene::new();
        let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![step]) });
        assert_eq!(outcome.done.len(), 1, "{}", outcome.for_ai());
    }
}

/// The wheel, the pointer and drawings go where the AI says, and leave the keyboard where it is.
#[test]
fn a_list_on_the_other_screen_scrolls_without_a_click() {
    let scene = Scene::new();
    let steps = vec![on(2, scroll(600.0)), write("Hej")];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(scene.did(), ["scroll 600", "type Hej"], "{}", outcome.for_ai());
    assert_eq!(scene.pc.world().pointer, (3520, 635), "in the middle of the window there");
    assert_eq!(scene.typed(100), "Hej");

    // Drawings are only on one screen at a time.
    let circle = |screen: i32| on(screen, Step { w: Some(100.0), h: Some(100.0), ..with_place("circle", 300.0, 300.0) });
    let scene = Scene::new();
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![circle(2), circle(2), circle(1)]) });
    assert_eq!(outcome.done.len(), 2);
    assert!(outcome.for_ai().contains("only show on one screen at a time"), "{}", outcome.for_ai());
    assert!(scene.did().is_empty());
}

/// Nothing changes on screen 2, and the AI has to know that it isn't about screen 1.
#[test]
fn what_came_of_it_says_which_screen() {
    let scene = Scene::new();
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![on(2, click("Svara", 500.0, 500.0))]) });
    assert!(outcome.for_ai().contains("Nothing on screen 2 changed after that"), "{}", outcome.for_ai());
    // The browser comes up on screen 1 because of a click in the chat.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") { w.after(60, |w| w.bring(window(300, "browser.exe", 0))) });
    let steps = vec![on(2, click("Läs mer", 500.0, 500.0)), on(2, click("Svara", 500.0, 700.0))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    let heard = outcome.for_ai();
    assert!(heard.contains("The window in use is on screen 1 now.") && !heard.contains("so that one is shown"), "{heard}");
    assert_eq!(scene.did(), ["click 3520,635"], "it hasn't seen that yet");
}

/// The question is about the button that will be clicked, on the screen that it's on.
#[test]
fn a_question_is_about_the_right_screen() {
    let scene = Scene::careful();
    scene.pc.world().names = [((1280, 720), "Spara"), ((3520, 635), "Skicka")].into();
    let steps = vec![on(1, click("Spara", 500.0, 500.0)), on(2, click("Skicka", 500.0, 500.0))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    let asked = scene.asked.lock().unwrap().clone();
    let says = ["Click on screen 1 at (500, 500) → “Spara”", "Click on screen 2 at (500, 500) → “Skicka” (in chat)"];
    assert!(asked.len() == 1 && says.iter().all(|says| asked[0].contains(says)), "{asked:?}");
    assert_eq!(scene.did(), ["click 1280,720", "click 3520,635"], "{}", outcome.for_ai());
}

/// Both screens as they are now, and the steps.
fn both(scene: &Scene, steps: Vec<Step>) -> Outcome {
    scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) })
}

/// The last look only had screen 1 in it, since someone doesn't want to show screen 2 any more, or since Windows
/// gave no picture of it. The AI still thinks that it sees both. Or screen 2 has been unplugged since then.
#[test]
fn what_is_for_a_screen_that_isnt_there_is_never_done_on_another_one() {
    let mut wrong = Vec::new();
    for unplugged in [false, true] {
        for step in [click("", 500.0, 500.0), scroll(600.0), write("Vi ses")] {
            let scene = Scene::new();
            let seen = if unplugged { scene.seen_both() } else { scene.seen(0) };
            if unplugged {
                scene.pc.world().screens.truncate(1);
            }
            scene.carries_out(Group { seen: Some(seen), ..scene.group(vec![on(2, step)]) });
            if !scene.did().is_empty() {
                wrong.push(format!("unplugged {unplugged}: {:?}, with the pointer at {:?}", scene.did(), scene.pc.world().pointer));
            }
        }
    }
    assert!(wrong.is_empty(), "that was for screen 2: {wrong:#?}");
}

/// The same without Allow everything. They are asked about a click on screen 2, and it lands in the letter on
/// screen 1, which happens to have a button with that name.
#[test]
fn a_yes_to_a_click_on_screen_2_is_never_one_on_screen_1() {
    let scene = Scene::careful();
    scene.pc.world().names = [((1280, 720), "Skicka")].into();
    scene.finds(|words, _, _| found(How::Name, words, (1280, 720)));
    let outcome = scene.does(vec![on(2, click("Skicka", 500.0, 500.0))]);
    let asked = scene.asked.lock().unwrap().clone();
    assert!(scene.did().is_empty(), "they said yes to {asked:?}, and it did {:?}: {}", scene.did(), outcome.for_ai());
}

/// “Pausa musiken och skriv vi ses i chatten.” The chat is on screen 2, and a letter on screen 1 has the keyboard.
/// Neither the key for the music nor Ctrl+C moves the keyboard.
#[test]
fn keys_that_leave_the_keyboard_alone_dont_let_text_in_on_the_wrong_screen() {
    let mut wrong = Vec::new();
    for careful in [false, true] {
        for first in [vec![on(2, press("playpause"))], vec![on(1, press("ctrl+a")), on(1, press("ctrl+c"))]] {
            let scene = if careful { Scene::careful() } else { Scene::new() };
            let steps = first.into_iter().chain([on(2, write("Vi ses"))]).collect();
            let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
            if !scene.typed(100).is_empty() {
                wrong.push(format!("{:?} {}", scene.did(), outcome.for_ai()));
            }
        }
    }
    assert!(wrong.is_empty(), "it was written in the letter: {wrong:#?}");
}

/// The AI scrolls in the chat on screen 2, and then makes a new document on screen 1. That takes a second, and
/// meanwhile a message comes in the chat.
#[test]
fn a_message_on_screen_2_is_no_new_document_on_screen_1() {
    let scene = Scene::new();
    let old = Arc::new(Mutex::new(None));
    let letter = old.clone();
    scene.leads_to(move |w, did| if did.starts_with("press ctrl+n") {
        w.after(300, |w| w.paint(1, [600, 700, 900, 200], 60));
        let letter = letter.clone();
        w.after(1000, move |w| {
            // This is what stands in the old one when the new one comes up in the same window.
            *letter.lock().unwrap() = Some(w.typed.remove(&100).unwrap_or_default());
            w.paint(0, [100, 100, 1500, 800], 60);
        });
    });
    let steps = vec![on(2, scroll(600.0)), on(1, press("ctrl+n")), on(1, write("Hej"))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    std::thread::sleep(Duration::from_millis(1200));
    let new = scene.typed(100);
    let old = old.lock().unwrap().clone();
    assert_eq!((old.as_deref(), new.as_str()), (Some(""), "Hej"), "in the old document and in the new one: {:?} {}", scene.did(), outcome.for_ai());
}

/// Nothing else happens on screen 2, and the new document comes up on screen 1 at once.
#[test]
fn text_waits_for_a_new_document_on_the_screen_where_the_keys_went() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") { w.after(300, |w| w.paint(0, [100, 100, 1500, 800], 60)) });
    let steps = vec![on(2, scroll(600.0)), on(1, press("ctrl+n")), on(1, write("Hej"))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(scene.typed(100), "Hej", "{:?} {}", scene.did(), outcome.for_ai());
}

/// “Kopiera bilden i chatten till brevet.” It's pasted on screen 1, and the AI has to hear that, or it pastes it
/// once more.
#[test]
fn what_is_pasted_on_screen_1_isnt_looked_for_on_screen_2() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+v") { w.after(100, |w| w.paint(0, [600, 400, 900, 500], 60)) });
    let copy = Step { w: Some(200.0), h: Some(200.0), ..with_place("copy_region", 300.0, 300.0) };
    let steps = vec![on(1, click("", 500.0, 500.0)), on(2, copy), on(1, press("ctrl+v"))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(scene.did(), ["click 1280,720", "copy", "press ctrl+v in 100"]);
    assert!(!outcome.for_ai().contains("Nothing on screen"), "{}", outcome.for_ai());
    assert_eq!(outcome.used, [0, 1, 0], "the screens that something was done on");
}

/// The AI can't know where an app comes up, but it has to say a screen for every step.
#[test]
fn the_wheel_goes_to_the_app_that_was_opened() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_millis(50), window(300, "word.exe", 1)));
    let steps = vec![on(1, with("open", "word")), on(1, scroll(600.0))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(scene.did(), ["open word", "scroll 600"], "{}", outcome.for_ai());
    let pointer = scene.pc.world().pointer;
    assert!(pointer.0 >= 2560, "it turned at {pointer:?}, in the letter on screen 1: {}", outcome.for_ai());
}

/// The download is on screen 2, and the letter in use on screen 1 has the same word in it. The helper looks in the
/// app in front, too (`is_there`), and tells where it is.
#[test]
fn a_wait_for_words_is_for_the_screen_that_it_says() {
    let scene = Scene::new();
    scene.finds(|words, _, _| found(How::Text, words, (500, 500)));
    let wait = Step { action: "wait".into(), target: Some("Klart".into()), seconds: Some(1), effect: Some("none".into()), ..Default::default() };
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![on(2, wait)]) });
    assert!(!outcome.for_ai().contains("is there now"), "{}", outcome.for_ai());
}

/// Someone has chosen a file on the desktop, on screen 1. The AI wants to delete a mail on screen 2, where the mail
/// program is in front. Windows' own desktop counts as being where the pointer is.
#[test]
fn keys_for_a_window_on_screen_2_never_go_to_the_desktop_on_screen_1() {
    let scene = Scene::new();
    {
        let mut w = scene.pc.world();
        (w.desktop, w.pointer) = (Some(1), (500, 500));
        w.windows = vec![Window { field: None, ..window(1, "explorer.exe", 0) }, window(200, "mail.exe", 1)];
    }
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![on(2, press("delete"))]) });
    assert!(scene.did().is_empty(), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The AI wants to send something in the chat on screen 2, and hasn't clicked there. Nobody is asked about keys that
/// won't be pressed, and least of all in the name of another app.
#[test]
fn nobody_is_asked_about_keys_that_wont_be_pressed() {
    let scene = Scene::careful();
    let send = Step { effect: Some("send".into()), ..press("enter") };
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![on(2, send)]) });
    let asked = scene.asked.lock().unwrap().clone();
    assert!(scene.did().is_empty() && outcome.failed, "{:?}", scene.did());
    assert!(asked.is_empty(), "they allowed {asked:?}, and then: {}", outcome.for_ai());
}

/// A link in the chat on screen 2 opens in the browser on screen 1, and that goes on loading.
#[test]
fn what_still_moves_is_on_the_screen_where_it_moves() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") {
        w.after(200, |w| {
            w.bring(window(300, "browser.exe", 0));
            w.film = Some((0, [1200, 700, 80, 80]));
        });
    });
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(vec![on(2, click("Läs mer", 500.0, 500.0))]) });
    let heard = outcome.for_ai();
    assert!(outcome.still_moves && heard.contains("in use is on screen 1"), "{heard}");
    assert!(!heard.contains("Something on screen 2 is still moving"), "{heard}");
}

/// Alt+Tab goes to the chat on screen 2, and something is written there. Then Glide scrolls on screen 1.
#[test]
fn the_ai_hears_which_screen_the_window_in_use_is_on() {
    let scene = Scene::new();
    let steps = vec![on(1, press("alt+tab")), on(2, write("Hej")), on(1, scroll(600.0))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    let heard = outcome.for_ai();
    assert_eq!((scene.typed(200).as_str(), scene.pc.active_window()), ("Hej", 200), "{heard}");
    assert!(!heard.contains("in use is on screen 1"), "it's the chat on screen 2: {heard}");
}

/// “Nästa bild”, in the notes on screen 1. The picture on screen 2 changes at once, and the AI waits for that.
#[test]
fn a_wait_knows_what_a_click_on_the_other_screen_has_led_to() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") { w.paint(1, [300, 300, 900, 600], 40) });
    let wait = Step { action: "wait".into(), seconds: Some(3), effect: Some("none".into()), ..Default::default() };
    let steps = vec![on(1, click("Nästa", 500.0, 500.0)), on(2, wait)];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert!(outcome.for_ai().contains("something changed"), "{}", outcome.for_ai());
}

/// They have said yes to a click on each screen. Just before the first one, something else comes to the place on
/// screen 2. What Glide does on screen 1 says nothing about that.
#[test]
fn a_yes_is_only_for_what_was_there_on_each_screen() {
    let scene = Scene::careful();
    scene.pc.world().names = [((1280, 720), "Spara"), ((3520, 635), "Skicka")].into();
    let (pc, mut looks) = (scene.pc.clone(), 0);
    scene.finds(move |words, at, _| {
        looks += 1;
        // Both have been looked up and asked about, and this is the look before the first click.
        if looks == 3 {
            pc.world().paint(1, [900, 500, 120, 80], 30);
        }
        found(How::Name, words, at.unwrap())
    });
    let steps = vec![on(1, click("Spara", 500.0, 500.0)), on(2, click("Skicka", 500.0, 500.0))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(scene.asked.lock().unwrap().len(), 1);
    assert_eq!(scene.did(), ["click 1280,720"], "{}", outcome.for_ai());
}

/// The chat on screen 2 is busy, and comes to the front a moment after Glide has clicked in it.
#[test]
fn a_window_that_glide_clicked_itself_ends_nothing() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click 3520") {
        w.bring_id(100);
        w.after(80, |w| w.bring_id(200));
    });
    let steps = vec![on(2, click("Svara", 500.0, 500.0)), on(1, scroll(600.0)), on(1, scroll(600.0))];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), ..scene.group(steps) });
    assert_eq!(outcome.done.len(), 3, "{:?} {}", scene.did(), outcome.for_ai());
}

/// The AI scrolls to a name in a list on screen 2, and clicks on it without a place.
#[test]
fn a_name_on_the_other_screen_is_scrolled_to_and_clicked() {
    for front_has_it in [false, true] {
        let scene = Scene::new();
        let pc = scene.pc.clone();
        scene.finds(move |words, at, _| {
            let gone = pc.world().did.iter().any(|did| did.starts_with("go to"));
            match at {
                Some((x, y)) if x >= 2560 && gone && (x - 3000).abs() < 300 && (y - 500).abs() < 150 => found(How::Name, words, (3000, 500)),
                Some((x, _)) if x >= 2560 => another_row("Skövde", at.unwrap()),
                None if front_has_it => found(How::Name, words, (400, 400)),
                _ => nothing(),
            }
        });
        scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(1, [30, 130, 340, 240], 40)));
        let there = on(2, Step { x: Some(229.0), y: Some(375.0), ..scroll_to("Örebro", None) });
        let clicks = on(2, Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) });
        let outcome = both(&scene, vec![on(1, click("", 100.0, 100.0)), there, clicks]);
        let did = scene.did();
        assert_eq!(did.last().map(String::as_str), Some("click 3000,500"), "{front_has_it} {did:?} {}", outcome.for_ai());
    }
}

/// Only the list in the letter app on screen 1 has the words, and the AI says screen 2 without a place.
#[test]
fn a_click_without_a_place_never_goes_to_another_screen_than_it_says() {
    for careful in [false, true] {
        let scene = if careful { Scene::careful() } else { Scene::new() };
        scene.finds(|words, _, _| found(How::Name, words, (400, 400)));
        let outcome = both(&scene, vec![on(2, Step { x: None, y: None, ..click("Skicka", 0.0, 0.0) })]);
        assert!(scene.did().is_empty(), "{careful} {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// The first click is done, and the one on screen 2 needs a closer look there.
#[test]
fn a_closer_look_is_on_the_screen_of_its_step() {
    for careful in [false, true] {
        let scene = if careful { Scene::careful() } else { Scene::new() };
        scene.finds(|words, at, _| if words == "Svara" { several(2) } else { found(How::Name, words, at.unwrap_or((400, 400))) });
        let outcome = both(&scene, vec![on(1, click("Kopiera", 500.0, 500.0)), on(2, click("Svara", 300.0, 300.0))]);
        assert_eq!(scene.did(), ["click 1280,720"], "{careful} {}", outcome.for_ai());
        if let Some((step, area)) = &outcome.closer {
            assert_eq!((step.screen, area.map(|a| a.screen)), (Some(2), Some(1)));
        }
        // With a question first, all that comes after the first step waits for the next call.
        assert!(outcome.closer.is_some() || outcome.for_ai().contains("weren’t done"), "{careful} {}", outcome.for_ai());
    }
}

/// A drag on screen 2, with a question first.
#[test]
fn a_drag_on_the_other_screen_goes_there() {
    for careful in [false, true] {
        let mut scene = if careful { Scene::careful() } else { Scene::new() };
        scene.cfg.review = ReviewMode::All;
        let outcome = both(&scene, vec![on(1, scroll(600.0)), on(2, drag(("Rapport", 200.0, 200.0), ("Papperskorgen", 800.0, 800.0)))]);
        assert_eq!(scene.did().last().map(String::as_str), Some("drag 2944,311 to 4096,959"), "{careful} {:?} {}", scene.did(), outcome.for_ai());
        assert_eq!(scene.asked.lock().unwrap().len(), usize::from(careful));
    }
}

/// Something changes on screen 1 while the AI waits for something on screen 2.
#[test]
fn a_wait_without_words_is_for_its_own_screen() {
    let scene = Scene::new();
    scene.pc.world().after(300, |w| w.paint(0, [300, 300, 900, 600], 40));
    let wait = Step { action: "wait".into(), seconds: Some(2), effect: Some("none".into()), ..Default::default() };
    let outcome = both(&scene, vec![on(2, wait)]);
    assert!(outcome.for_ai().contains("nothing new came up"), "{}", outcome.for_ai());
}

/// A menu of the chat on screen 2 is a window of its own.
#[test]
fn a_menu_on_the_other_screen_is_clicked() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("right click") {
        w.windows.insert(0, Window { field: None, ..window(400, "chat.exe", 1) });
        w.menus.push(400);
        w.paint(1, [960, 540, 200, 300], 90);
    } else if did.starts_with("click") {
        w.windows.retain(|w| w.id != 400);
        w.copies += 1;
        w.paint(1, [960, 540, 200, 300], 235);
    });
    let steps = vec![on(2, Step { action: "right_click".into(), ..click("Meddelande", 500.0, 500.0) }), on(2, click("Kopiera", 550.0, 600.0)), on(1, click("Klistra in här", 300.0, 300.0)), on(1, press("ctrl+v"))];
    let outcome = both(&scene, steps);
    assert_eq!(scene.did(), ["right click 3520,635", "click 3616,743", "click 768,432", "press ctrl+v in 100"], "{}", outcome.for_ai());
}

/// A window lies over both screens and is in use. The AI clicks and writes in the part on each of them.
#[test]
fn a_window_over_both_screens_is_the_same_on_either() {
    let scene = Scene::new();
    scene.pc.world().wide.push(200);
    scene.pc.world().bring_id(200);
    let seen = View::take(&scene.pc, 1, true, 200).unwrap();
    let steps = vec![on(1, write("a")), on(1, click("Nästa", 300.0, 300.0)), on(2, click("Klar", 400.0, 400.0)), on(1, write("b"))];
    let outcome = scene.carries_out(Group { seen: Some(seen), ..scene.group(steps) });
    assert_eq!((scene.typed(200).as_str(), outcome.done.len()), ("ab", 4), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Words that the AI takes for granted are further down in a list on screen 2.
#[test]
fn glide_scrolls_to_a_row_on_the_other_screen_and_clicks_nothing() {
    for careful in [false, true] {
        let scene = if careful { Scene::careful() } else { Scene::new() };
        scene.finds(|_, at, _| at.map_or_else(nothing, |at| another_row("Skövde", at)));
        scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(1, [30, 130, 340, 240], 40)));
        let outcome = both(&scene, vec![on(2, click("Örebro", 300.0, 300.0))]);
        assert_eq!(scene.did(), ["show Örebro"], "{careful} {}", outcome.for_ai());
        assert!(outcome.brought_on.as_deref() == Some("Örebro") && outcome.for_ai().contains("Glide has scrolled to it"), "{}", outcome.for_ai());
    }
}

/// A drawing and the pointer on screen 2, and then a click and keys on screen 1.
#[test]
fn the_pointer_and_drawings_leave_the_keyboard_alone() {
    let scene = Scene::new();
    let ring = on(2, Step { w: Some(100.0), h: Some(100.0), ..with_place("circle", 300.0, 300.0) });
    let outcome = both(&scene, vec![ring, on(2, with_place("move", 500.0, 500.0)), on(1, write("Hej"))]);
    assert_eq!((scene.typed(100).as_str(), outcome.done.len()), ("Hej", 3), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Steps with a screen that nobody but the AI sets change nothing.
#[test]
fn a_screen_means_nothing_for_a_built_in_command() {
    for origin in [Origin::LocalCommand, Origin::Workflow, Origin::NumberedClick] {
        let scene = Scene::new();
        let outcome = scene.carries_out(Group::of(origin, vec![on(2, click("", 500.0, 500.0)), on(2, press("ctrl+s"))]));
        assert_eq!(scene.did(), ["click 1280,720", "press ctrl+s in 100"], "{origin:?} {}", outcome.for_ai());
    }
}

/// The app that the AI opens comes up on screen 2. The rest is written there, and the clicks wait.
#[test]
fn an_app_that_comes_up_on_the_other_screen_gets_its_text() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_millis(50), window(300, "word.exe", 1)));
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.windows[0].field = Some(("a new document", true));
        w.paint(1, [200, 200, 900, 600], 90);
    });
    let steps = vec![on(1, click("Kopiera", 500.0, 500.0)), on(1, with("open", "word")), on(1, press("ctrl+n")), on(1, write("Hej")), on(1, click("Spara", 300.0, 300.0))];
    let outcome = both(&scene, steps);
    assert_eq!((scene.typed(300).as_str(), scene.did().len()), ("Hej", 4), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Ctrl+S in the letter on screen 1 brings up a dialog on screen 2, where that app had it the last time.
#[test]
fn a_dialog_on_the_other_screen_gets_the_name() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+s") {
        w.after(400, |w| {
            w.bring(Window { field: Some(("name", true)), ..window(101, "letter.exe", 1) });
            w.owners.insert(101, 100);
            w.paint(1, [500, 300, 900, 500], 90);
        });
    });
    for screen in [1, 2] {
        let steps = vec![on(1, press("ctrl+s")), on(screen, write("Budget")), on(screen, press("enter"))];
        let outcome = both(&scene, steps);
        assert_eq!(scene.typed(101), "Budget", "{screen} {:?} {}", scene.did(), outcome.for_ai());
        let mut w = scene.pc.world();
        w.windows.retain(|w| w.id != 101);
        w.typed.clear();
        w.did.clear();
    }
}

/// The AI has looked closely at a part of screen 2, while a letter on screen 1 is in use.
#[test]
fn a_closer_look_counts_on_screen_2_too() {
    for careful in [false, true] {
        // Its place in the enlarged picture has been turned into one on screen 2 by now. 229, 282 is at 3000, 400.
        for (look, words, at) in [
            (Look::Enlarged(463.0, 473.0), "", (229.0, 282.0)),
            (Look::Closely, "Svara", (229.0, 282.0)),
            (Look::Either(229.0, 282.0, false), "Svara", (463.0, 473.0)),
            (Look::Again, "", (229.0, 282.0)),
        ] {
            let scene = if careful { Scene::careful() } else { Scene::new() };
            scene.finds(|words, at, _| at.filter(|(x, y)| (x - 3000).abs() < 60 && (y - 400).abs() < 60).map_or_else(nothing, |_| found(How::Name, words, (3000, 400))));
            let outcome = scene.carries_out(Group { seen: Some(scene.seen_both()), look, ..scene.group(vec![on(2, click(words, at.0, at.1))]) });
            assert_eq!(scene.did(), ["click 3000,400"], "{look:?} {careful} {}", outcome.for_ai());
        }
    }
}

/// The Start menu comes up on either screen, whichever the AI says.
#[test]
fn the_start_menu_gets_its_words_on_either_screen() {
    for (says, comes_up) in [(1, 0), (1, 1), (2, 0), (2, 1)] {
        let scene = Scene::new();
        scene.leads_to(move |w, did| if did.starts_with("press meta") { w.after(400, move |w| w.bring(window(500, "windows", comes_up))) });
        let steps = vec![on(2, scroll(600.0)), on(says, press("meta+s")), on(says, write("kalkylatorn")), on(says, press("enter"))];
        let outcome = both(&scene, steps);
        assert_eq!((scene.typed(500).as_str(), scene.did().last().map(String::as_str)), ("kalkylatorn", Some("press enter in 500")), "{says} {comes_up}: {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// After Alt+Tab to the chat on screen 2, a click that the AI planned for screen 1 waits for a look.
#[test]
fn a_click_after_alt_and_tab_waits() {
    let scene = Scene::new();
    let outcome = both(&scene, vec![on(1, press("alt+tab")), on(1, click("Spara", 500.0, 500.0))]);
    assert!(!scene.did().iter().any(|did| did.starts_with("click")) && outcome.for_ai().contains("in use is on screen 2"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// A link in a letter opens the browser on the other screen, and there the AI hasn't seen
/// anything yet.
#[test]
fn the_group_ends_when_a_window_comes_up_on_the_other_screen() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") { w.after(60, |w| w.bring(window(300, "browser.exe", 1))) });
    let outcome = scene.does(vec![click("Läs mer", 500.0, 500.0), scroll(600.0)]);
    assert_eq!((scene.did().len(), outcome.screen), (1, 1), "{:?}", scene.did());
    assert!(outcome.for_ai().contains("1 step(s) weren’t done"), "{}", outcome.for_ai());
}

/// The browser is in use on screen 1. The AI looks at screen 2 and clicks on a link in a mail
/// there, and the page comes up in that same browser.
#[test]
fn a_link_on_the_other_screen_may_open_in_the_window_that_was_in_use() {
    let scene = Scene::new();
    scene.pc.world().windows = vec![window(100, "browser.exe", 0), window(200, "mail.exe", 1)];
    scene.leads_to(|w, _| {
        w.after(300, |w| {
            w.bring_id(100);
            w.paint(0, [200, 200, 1500, 900], 60);
        });
    });
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![click("Läs mer", 500.0, 500.0)]) });
    assert_eq!(outcome.screen, 0, "{}", outcome.for_ai());
}

/// “Flytta den till andra skärmen.”
#[test]
fn a_window_that_goes_to_the_other_screen_is_followed() {
    let scene = Scene::new();
    scene.leads_to(|w, _| {
        w.after(150, |w| {
            w.windows[0].screen = 1;
            w.paint(0, [0, 0, 2560, 1440], 60);
        });
    });
    let outcome = scene.does(vec![press("meta+shift+right")]);
    assert_eq!(outcome.screen, 1, "{}", outcome.for_ai());
}

/// The PC is so busy that a look at the screen takes half a second. A window that has come up
/// meanwhile is still noticed.
#[test]
fn a_slow_look_misses_nothing() {
    let scene = Scene::new();
    scene.leads_to(|w, _| {
        w.a_look_takes = Duration::from_millis(500);
        w.after(700, |w| w.bring(window(300, "browser.exe", 1)));
    });
    let outcome = scene.does(vec![click("Läs mer", 500.0, 500.0)]);
    assert_eq!(outcome.screen, 1, "{}", outcome.for_ai());
}

/// A letter is in use on screen 1. The AI has gone to screen 2 and sees a browser there. What
/// it does is meant for that one.
#[test]
fn keys_and_the_wheel_go_to_the_screen_that_the_ai_sees() {
    let there = |steps: Vec<Step>| {
        let scene = Scene::new();
        scene.pc.world().windows = vec![window(100, "letter.exe", 0), window(200, "browser.exe", 1)];
        let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(steps) });
        (scene, outcome)
    };
    let (scene, outcome) = there(vec![press("ctrl+l"), write("svt.se"), press("enter")]);
    assert_eq!((scene.typed(100), scene.typed(200)), (String::new(), "svt.se".into()), "{}", outcome.for_ai());
    let (scene, _) = there(vec![scroll(600.0)]);
    let (x, _) = scene.pc.world().pointer;
    assert!(x >= 2560 && scene.did() == ["scroll 600"], "it turned at {x}: {:?}", scene.did());
    // A film in a corner stays on top, but nobody uses it.
    let scene = Scene::new();
    scene.pc.world().windows = vec![window(100, "letter.exe", 0), window(300, "film.exe", 1), window(200, "browser.exe", 1)];
    scene.pc.world().on_top = vec![300];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![press("ctrl+l"), write("svt.se")]) });
    assert_eq!((scene.typed(300), scene.typed(200)), (String::new(), "svt.se".into()), "{}", outcome.for_ai());
    // Nothing is open there, so there is nothing to press keys in.
    let scene = Scene::new();
    scene.pc.world().windows = vec![window(100, "letter.exe", 0)];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![press("ctrl+w")]) });
    assert!(scene.did().is_empty() && outcome.failed, "{:?}", scene.did());
}

/// A window lies over both screens. What someone clicks in it on one of them brings up
/// nothing on the other.
#[test]
fn a_window_over_both_screens_can_be_clicked_on_either() {
    let scene = Scene::new();
    scene.pc.world().wide.push(200);
    scene.pc.world().bring_id(200);
    scene.leads_to(|w, _| w.paint(0, [200, 0, 300, 40], 90));
    let outcome = scene.does(vec![click("Nästa", 300.0, 300.0), click("Klar", 400.0, 400.0)]);
    assert_eq!(scene.did(), ["click 768,432", "click 1024,576"], "{}", outcome.for_ai());
}

#[test]
fn a_chosen_screen_stays() {
    // The person has chosen one in Settings.
    let mut scene = Scene::new();
    scene.cfg.follow_screen = false;
    scene.leads_to(|w, _| w.bring(window(300, "browser.exe", 1)));
    assert_eq!(scene.does(vec![click("Läs mer", 500.0, 500.0)]).screen, 0);
    // The AI wants to see the other one, where nothing is in use.
    let scene = Scene::new();
    let other = Step { action: "switch_screen".into(), screen: Some(2), effect: Some("none".into()), ..Default::default() };
    assert_eq!(scene.does(vec![other]).screen, 1);
}

/// The Start menu needs a moment, and comes up on the other screen than the AI works on.
#[test]
fn enter_goes_to_a_start_menu_that_is_slow() {
    let scene = Scene::new();
    scene.pc.world().bring_id(200);
    scene.leads_to(|w, did| if did.starts_with("press meta") { w.after(400, |w| w.bring(window(500, "windows", 0))) });
    let steps = vec![press("meta+s"), write("kalkylatorn"), press("enter")];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(steps) });
    assert_eq!(scene.did().last().map(String::as_str), Some("press enter in 500"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The AI goes to the other screen and waits for something there, in one call.
#[test]
fn a_wait_after_another_screen_looks_there() {
    let scene = Scene::new();
    scene.finds(|words, at, _| if at.is_some_and(|(x, _)| x >= 2560) { found(How::Text, words, at.unwrap()) } else { nothing() });
    let other = Step { action: "switch_screen".into(), screen: Some(2), effect: Some("none".into()), ..Default::default() };
    let wait = Step { action: "wait".into(), target: Some("Klart".into()), seconds: Some(2), ..Default::default() };
    let outcome = scene.does(vec![other, wait]);
    // It hasn't seen that screen, so it's news to it.
    assert!(outcome.for_ai().contains("“Klart” is there now"), "{}", outcome.for_ai());
}

/// A window is closed, and the one that was used before it is on the other screen. The next
/// step opens something, which needs no look.
#[test]
fn an_app_is_opened_after_a_window_has_been_closed() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_millis(50), window(300, "word.exe", 0)));
    scene.leads_to(|w, did| if did.starts_with("press alt+f4") { w.windows.retain(|w| w.id != 100) });
    let outcome = scene.does(vec![press("alt+f4"), with("open", "word")]);
    assert_eq!(scene.did().last().map(String::as_str), Some("open word"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Only the first thing that an AI opens is compared with what the person asked for.
#[test]
fn a_name_that_was_heard_wrong_is_only_told_for_the_first_thing_to_open() {
    let scene = Scene::new();
    for (id, name) in [(300, "spotify"), (400, "Ljudinspelaren")] {
        scene.pc.world().apps.insert(name.into(), (Duration::from_millis(50), window(id, "app.exe", 0)));
    }
    scene.pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
    let asked = |steps| Group { to_open: Some("ljudspelaren".into()), ..scene.group(steps) };
    let outcome = scene.carries_out(asked(vec![with("open", "spotify"), press("ctrl+n")]));
    assert!(scene.did().is_empty() && outcome.failed && outcome.done.is_empty(), "{:?} {}", scene.did(), outcome.for_ai());
    let outcome = scene.carries_out(asked(vec![with("open", "Ljudinspelaren"), with("open", "spotify")]));
    assert_eq!(scene.did(), ["open Ljudinspelaren", "open spotify"], "{}", outcome.for_ai());
}

/// Many apps move to where they were last time just after they come up. What the AI asked for is
/// meant for the app, whichever screen it's on.
#[test]
fn an_app_that_moves_to_the_other_screen_still_gets_its_text() {
    for moves_after in [150, 600] {
        let scene = Scene::new();
        scene.pc.world().apps.insert("word".into(), (Duration::from_millis(300), window(300, "word.exe", 0)));
        scene.leads_to(move |w, did| match did {
            "open word" => w.after(300 + moves_after, |w| {
                if let Some(word) = w.windows.iter_mut().find(|w| w.id == 300) {
                    word.screen = 1;
                }
                w.paint(0, [0, 0, 2560, 1440], 120);
                w.paint(1, [0, 0, 1920, 1080], 60);
            }),
            did if did.starts_with("press ctrl+n") => {
                let screen = w.windows.iter().find(|w| w.id == 300).map_or(0, |w| w.screen);
                w.paint(screen, [200, 0, 300, 40], 90);
                w.windows[0].field = Some(("a new document", true));
            }
            _ => {}
        });
        let outcome = scene.does(vec![with("open", "word"), press("ctrl+n"), write(LETTER)]);
        assert_eq!(scene.typed(300), LETTER, "{moves_after}: {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// “Flytta webbläsaren hit.” The AI has gone to screen 2 and sees the browser there. A letter
/// is in use on screen 1.
#[test]
fn the_window_that_is_moved_is_the_one_that_the_ai_sees() {
    for keys in ["shift+meta+left", "meta+up", "meta+left"] {
        let scene = Scene::new();
        scene.pc.world().windows = vec![window(100, "letter.exe", 0), window(200, "browser.exe", 1)];
        let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![press(keys)]) });
        assert_eq!(scene.did().last(), Some(&format!("press {keys} in 200")), "{:?} {}", scene.did(), outcome.for_ai());
    }
}

/// A window lies over both screens, with the most of it on screen 2, and it's the one in use.
/// The AI looks at screen 1, where a part of it is in front of the letter.
#[test]
fn keys_go_to_a_window_that_lies_over_both_screens() {
    let scene = Scene::new();
    scene.pc.world().wide.push(200);
    scene.pc.world().bring_id(200);
    let outcome = scene.does(vec![write("hej")]);
    assert_eq!((scene.typed(100).as_str(), scene.typed(200).as_str()), ("", "hej"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// “Skapa en ny mapp här.” The person has clicked on the desktop on screen 2, beside a browser.
/// Windows' desktop covers both screens and counts as being on the first one.
#[test]
fn keys_go_to_the_desktop_when_that_is_in_use() {
    for with_a_browser in [true, false] {
        let scene = Scene::new();
        {
            let mut w = scene.pc.world();
            w.desktop = Some(1);
            w.pointer = (3000, 500);
            w.windows = vec![Window { field: None, ..window(1, "explorer.exe", 0) }];
            if with_a_browser {
                w.windows.push(window(200, "browser.exe", 1));
            }
        }
        let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![press("ctrl+shift+n")]) });
        assert_eq!(scene.did(), ["press ctrl+shift+n in 1"], "{}", outcome.for_ai());
    }
}

/// The person has clicked on the desktop on screen 1, and the AI has gone to a browser that
/// fills screen 2. The pointer may be over the browser, too.
#[test]
fn keys_go_to_the_browser_that_hides_the_desktop() {
    for (pointer, covered) in [((500, 500), vec![]), ((3000, 500), vec![1])] {
        let scene = Scene::new();
        {
            let mut w = scene.pc.world();
            (w.desktop, w.pointer, w.covered) = (Some(1), pointer, covered);
            w.windows = vec![Window { field: None, ..window(1, "explorer.exe", 0) }, window(200, "browser.exe", 1)];
        }
        let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![press("ctrl+l"), write("svt.se"), press("enter")]) });
        assert_eq!(scene.typed(200), "svt.se", "{pointer:?}: {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// “Döp om mappen till Budget.” It lies on the desktop on screen 2, beside a chat.
#[test]
fn a_folder_on_the_desktop_gets_its_new_name_and_not_the_chat() {
    let scene = Scene::new();
    {
        let mut w = scene.pc.world();
        (w.desktop, w.pointer) = (Some(1), (3000, 500));
        w.windows = vec![Window { field: Some(("icons", false)), ..window(1, "explorer.exe", 0) }, window(200, "chat.exe", 1)];
    }
    scene.leads_to(|w, did| if did.starts_with("press f2") && w.windows[0].id == 1 {
        w.windows[0].field = Some(("name", true));
    });
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![press("f2"), write("Budget"), press("enter")]) });
    assert_eq!((scene.typed(1).as_str(), scene.typed(200).as_str()), ("Budget", ""), "{:?} {}", scene.did(), outcome.for_ai());
}

// ------------------------------------------------------------ further down

/// “Leta upp Örebro i listan”, with a list that only shows some of the towns. `shows` tells
/// whether Örebro can be seen by now. Until then, another one is where the AI points.
fn long_list(scene: &Scene, shows: impl Fn(&World) -> bool + Send + 'static) {
    let pc = scene.pc.clone();
    scene.finds(move |words, at, _| match (words, at) {
        ("Örebro", _) if shows(&pc.world()) => found(How::Name, "Örebro", (250, 430)),
        (_, Some(at)) => another_row("Skövde", at),
        _ => Answer::default(),
    });
}

/// It goes on for so many notches of the wheel, up and down from where it is. Returns where it is.
fn that_scrolls(scene: &Scene, up: i32, down: i32) -> Arc<AtomicI32> {
    let at = Arc::new(AtomicI32::new(0));
    let place = at.clone();
    let paint = |w: &mut World, at: i32| w.paint(0, [30, 130, 340, 240], (120 + 10 * at) as u8);
    paint(&mut scene.pc.world(), 0);
    scene.leads_to(move |w, did| {
        if let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()) {
            let now = (place.load(Ordering::SeqCst) + dy / 120).clamp(-up, down);
            place.store(now, Ordering::SeqCst);
            paint(w, now);
        }
    });
    at
}

/// It tells how much of it there is above and below. One notch moves `one` part of what shows, and
/// when it has come to its end, the page around it moves. Returns how much there is above.
fn that_tells(scene: &Scene, one: f64, above: f64, below: f64) -> Arc<Mutex<f64>> {
    let at = Arc::new(Mutex::new(above));
    let (place, all) = (at.clone(), above + below);
    let pane = move |above: f64| Pane { id: 0, left: 30, top: 130, width: 340, height: 340, above, below: all - above };
    scene.pc.world().pane = Some(pane(above));
    let mut shade = 40u8;
    scene.leads_to(move |w, did| {
        if let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<f64>().ok()) {
            let mut at = place.lock().unwrap();
            *at = (*at + one * dy / 120.0).clamp(0.0, all);
            w.pane = Some(pane(*at));
            shade = shade.wrapping_add(23);
            w.paint(0, [30, 130, 900, 900], shade);
        }
    });
    at
}

/// The same, and it tells how far apart Glide has looked at it, counted in how much of it that shows.
/// At 1 a row may only have shown in part, half of it each time.
fn that_tells_what_was_missed(scene: &Scene, one: f64, above: f64, below: f64) -> (Arc<Mutex<f64>>, impl Fn() -> f64 + use<>) {
    let place = that_tells(scene, one, above, below);
    let looks = Arc::new(Mutex::new(Vec::new()));
    let (all, at) = (looks.clone(), place.clone());
    long_list(scene, move |_| {
        all.lock().unwrap().push(*at.lock().unwrap());
        false
    });
    (place, move || {
        let mut looks = looks.lock().unwrap().clone();
        looks.sort_by(f64::total_cmp);
        looks.windows(2).map(|two| two[1] - two[0]).fold(0.0, f64::max)
    })
}

/// A list that the program draws by itself, with a row for every 30 pixels between 130 and 670. It
/// tells nothing, but each row looks different. A notch moves it so many pixels, and it glides there in
/// `parts`. Örebro is on one of the rows, and can be seen where that is by then.
fn that_only_shows(scene: &Scene, notch: i32, rows: i32, wanted: i32, parts: i32) -> Arc<AtomicI32> {
    const HIGH: i32 = 540;
    let at = Arc::new(AtomicI32::new(0));
    fn draw(w: &mut World, scrolled: i32) {
        w.paint(0, [20, 130, 420, HIGH as usize], 250);
        for row in scrolled / 30..=(scrolled + HIGH) / 30 {
            let (top, end) = ((130 + 30 * row - scrolled + 8).clamp(130, 130 + HIGH), (130 + 30 * row - scrolled + 22).clamp(130, 130 + HIGH));
            w.paint(0, [30, top as usize, 380, (end - top) as usize], (20 + row * 7 % 200) as u8);
        }
    }
    draw(&mut scene.pc.world(), 0);
    let place = at.clone();
    scene.finds(move |words, _, _| {
        let y = 130 + 30 * wanted + 15 - place.load(Ordering::SeqCst);
        if words == "Örebro" && (140..660).contains(&y) { found(How::Text, words, (100, y)) } else { nothing() }
    });
    let place = at.clone();
    scene.leads_to(move |w, did| {
        let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()) else { return };
        for part in 0..parts {
            let place = place.clone();
            w.after(40 * part as u64, move |w| {
                let now = (place.load(Ordering::SeqCst) + dy / 120 * notch / parts).clamp(0, 30 * rows - HIGH);
                place.store(now, Ordering::SeqCst);
                draw(w, now);
            });
        }
    });
    at
}

/// As the last one, but `high` pixels, with 90 rows, and in a program that takes its time: it says for
/// each turn of the wheel and each notch of that how many milliseconds it takes. What comes after
/// is done after it, also a click. The row under the pointer has a color of its own, and further down
/// on the screen is a line that says which rows can be seen. Returns the rows that were clicked, and how
/// far apart anyone has looked at the list, counted in how much of it that shows.
fn that_takes_its_time(scene: &Scene, high: i32, notch: i32, wanted: i32, takes: Takes) -> (Arc<Mutex<Vec<i32>>>, impl Fn() -> f64 + use<>) {
    const ROW: i32 = 30;
    let draw = move |w: &mut World, scrolled: i32| {
        w.paint(0, [20, 130, 420, high as usize], 250);
        let lit = (130..130 + high).contains(&w.pointer.1).then(|| (w.pointer.1 - 130 + scrolled) / ROW);
        for row in scrolled / ROW..=(scrolled + high) / ROW {
            let edge = |y: i32| (130 + ROW * row - scrolled + y).clamp(130, 130 + high);
            if lit == Some(row) {
                w.paint(0, [20, edge(0) as usize, 420, (edge(ROW) - edge(0)) as usize], 225);
            }
            // The names are of different lengths, and letters look different in each row of pixels.
            for y in (8..22).filter(|y| edge(y + 1) > edge(*y)) {
                w.paint(0, [40, edge(y) as usize, 60 + (row * 37 % 100) as usize, 1], (20 + (row * 7 + y * 53) % 180) as u8);
            }
        }
        w.paint(0, [30, 1000, 80 + (scrolled / ROW % 9) as usize * 8, 14], 90);
    };
    let (at, looks, clicked) = (Arc::new(AtomicI32::new(0)), Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let (place, all) = (at.clone(), looks.clone());
    scene.finds(move |words, _, _| {
        let now = place.load(Ordering::SeqCst);
        all.lock().unwrap().push(now);
        let y = 130 + ROW * wanted + ROW / 2 - now;
        if words == "Örebro" && (140..120 + high).contains(&y) { found(How::Text, words, (100, y)) } else { nothing() }
    });
    let (rows, mut turn, mut free) = (clicked.clone(), 0, Instant::now());
    scene.leads_to(move |w, did| {
        free = free.max(Instant::now());
        let place = at.clone();
        if let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()) {
            turn += 1;
            for n in 0..dy.abs() / 120 {
                free += Duration::from_millis(takes(turn, n));
                let place = place.clone();
                w.after(free.saturating_duration_since(Instant::now()).as_millis() as u64, move |w| {
                    let now = (place.load(Ordering::SeqCst) + dy.signum() * notch).clamp(0, 90 * ROW - high);
                    place.store(now, Ordering::SeqCst);
                    draw(w, now);
                });
            }
        } else if let Some((_, y)) = did.strip_prefix("click ").and_then(|at| at.split_once(',')) {
            let (rows, y) = (rows.clone(), y.parse::<i32>().unwrap());
            w.after(free.saturating_duration_since(Instant::now()).as_millis() as u64 + 5, move |_| rows.lock().unwrap().push((y - 130 + place.load(Ordering::SeqCst)) / ROW));
        }
    });
    draw(&mut scene.pc.world(), 0);
    (clicked, move || {
        let mut looks = looks.lock().unwrap().clone();
        looks.sort();
        f64::from(looks.windows(2).map(|two| two[1] - two[0]).max().unwrap_or(0)) / f64::from(high)
    })
}

fn turns(did: &[i32]) -> Vec<String> {
    did.iter().map(|dy| format!("scroll {dy}")).collect()
}

fn scroll_to(words: &str, dy: Option<f64>) -> Step {
    Step { target: Some(words.into()), dy, x: Some(100.0), y: Some(200.0), ..scroll(0.0) }
}

/// The app knows where it is, and scrolls there when it's asked.
#[test]
fn the_app_scrolls_to_a_name_that_it_has_further_down() {
    let scene = Scene::new();
    long_list(&scene, |w| w.did.iter().any(|did| did == "go to Örebro"));
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 40)));
    let clicks = Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) };
    let outcome = scene.does(vec![scroll_to("Örebro", None), clicks]);
    assert_eq!(scene.did(), ["go to Örebro", "click 250,430"], "{}", outcome.for_ai());
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”. Clicked “Örebro”."), "{}", outcome.for_ai());
    // A real AI that didn't ask for the click took it for granted.
    scene.pc.world().did.clear();
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 60)));
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(scene.did() == ["go to Örebro"] && outcome.for_ai().contains("nothing has been clicked"), "{:?} {}", scene.did(), outcome.for_ai());

    // It can be seen already, so the AI has to look before it clicks there. It may have said what
    // the list is called, and hears how to scroll that.
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|_| {}));
    let outcome = scene.does(vec![scroll_to("Örebro", Some(600.0)), click("Örebro", 100.0, 200.0)]);
    assert!(scene.did().len() == 1, "{:?}", scene.did());
    assert!(outcome.for_ai().contains("can be seen already") && outcome.for_ai().contains("use `scroll` with `dy`"), "{}", outcome.for_ai());
}

/// It isn't in the list that the AI points at, but there is a link with that name on the page.
#[test]
fn what_is_outside_the_list_is_looked_at_first() {
    let scene = Scene::new();
    long_list(&scene, |w| !w.did.is_empty());
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 40)));
    scene.pc.world().elsewhere = true;
    // Someone who clicks in the list doesn't mean that at all.
    scene.does(vec![click("Örebro", 100.0, 200.0)]);
    assert!(scene.did().is_empty(), "{:?}", scene.did());
    let outcome = scene.does(vec![scroll_to("Örebro", None), click("Örebro", 100.0, 200.0)]);
    assert!(scene.did() == ["go to Örebro"] && outcome.done.len() == 1, "{:?} {}", scene.did(), outcome.for_ai());
}

/// The next product further down has a “Köp”, too. The one that is meant is in view, but the page
/// has moved a bit since the AI saw it.
#[test]
fn nothing_scrolls_away_from_what_can_be_seen() {
    let scene = Scene::new();
    scene.finds(|_, _, _| nothing());
    scene.pc.world().further_down.insert("Köp".into(), Box::new(|_| {}));
    scene.pc.world().in_sight = Some((1300, 300));
    let outcome = scene.does(vec![click("Köp", 500.0, 500.0)]);
    assert!(scene.did().is_empty() && outcome.closer.is_some_and(|(_, area)| area.is_some()), "{:?}", scene.did());
    // What is on the other screen can't be seen by the AI.
    scene.pc.world().in_sight = Some((3000, 500));
    scene.does(vec![click("Köp", 500.0, 500.0)]);
    assert_eq!(scene.did(), ["show Köp"]);
}

/// “Välj en ort, till exempel Örebro” stands above the list. That can be seen, but isn't the town.
#[test]
fn words_in_a_longer_text_are_not_what_is_looked_for() {
    let clicks = || Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) };
    let scene = Scene::new();
    let pc = scene.pc.clone();
    scene.finds(move |words, _, _| match pc.world().did.is_empty() {
        false => found(How::Name, words, (250, 430)),
        true => found(How::Like, words, (400, 60)),
    });
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 40)));
    let outcome = scene.does(vec![scroll_to("Örebro", None), clicks()]);
    assert_eq!(scene.did(), ["go to Örebro", "click 250,430"], "{}", outcome.for_ai());

    // If nothing is called just that, the text may be what it means.
    let scene = Scene::new();
    scene.finds(|words, _, _| found(How::Like, words, (400, 60)));
    let outcome = scene.does(vec![scroll_to("Örebro", None), clicks()]);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("only in a longer text"), "{:?} {}", scene.did(), outcome.for_ai());

    // The same goes for a text that comes up. The AI gets to see it, and when it asks for the same
    // again, Glide looks further on for one that is called just that.
    for begins_there in [false, true] {
        let scene = Scene::new();
        let place = that_scrolls(&scene, 0, 9);
        let text_at = if begins_there { 0 } else { 2 };
        scene.finds(move |words, _, _| match place.load(Ordering::SeqCst) {
            at if at == text_at => found(How::Like, words, (400, 60)),
            6 => found(How::Name, words, (250, 230)),
            _ => nothing(),
        });
        let mut group = scene.group(vec![scroll_to("Örebro", None), clicks()]);
        let outcome = scene.carries_out(Group { seen: Some(scene.seen(0)), ..group });
        assert!(scene.did().len() == text_at as usize && outcome.for_ai().contains("only in a longer text"), "{:?} {}", scene.did(), outcome.for_ai());
        group = scene.group(vec![scroll_to("Örebro", None), clicks()]);
        let outcome = scene.carries_out(Group { seen: Some(scene.seen(0)), brought_on: outcome.brought_on.into_iter().collect(), ..group });
        assert!(scene.did().last().is_some_and(|did| did == "click 250,230"), "{:?} {}", scene.did(), outcome.for_ai());
    }

    // There may be none.
    let scene = Scene::new();
    that_scrolls(&scene, 0, 3);
    scene.finds(|words, _, _| found(How::Like, words, (400, 60)));
    let outcome = scene.carries_out(Group { brought_on: vec!["Örebro".into()], ..scene.group(vec![scroll_to("Örebro", None)]) });
    assert!(outcome.for_ai().contains("only came up in a longer text"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// An app that draws everything itself. Glide turns the wheel and looks.
#[test]
fn glide_scrolls_until_the_words_show() {
    for (dy, way) in [(None, "scroll 120"), (Some(-600.0), "scroll -120")] {
        let scene = Scene::new();
        long_list(&scene, |w| w.did.iter().filter(|did| did.starts_with("scroll")).count() == 3);
        let mut n = 0;
        scene.leads_to(move |w, _| {
            n += 1;
            w.paint(0, [30, 130, 340, 240], 40 + 20 * n);
        });
        let outcome = scene.does(vec![scroll_to("Örebro", dy), click("Örebro", 100.0, 200.0)]);
        assert_eq!(scene.did(), [way, way, way, "click 250,430"], "{}", outcome.for_ai());
    }
    // All of a page is large, and then the AI gives no place.
    let scene = Scene::new();
    let place = that_scrolls(&scene, 0, 9);
    long_list(&scene, move |_| place.load(Ordering::SeqCst) >= 4);
    let outcome = scene.does(vec![Step { x: None, y: None, ..scroll_to("Örebro", None) }]);
    assert_eq!(scene.did(), turns(&[240, 240]), "{}", outcome.for_ai());
}

/// A list that tells how long it is. A small one only has room for one notch, and nothing in it is
/// passed over. A page has room for several. And neither goes on when its end has come.
#[test]
fn the_list_itself_knows_when_it_has_ended() {
    for (one, (above, below), did) in [
        // Back to where it began, and on from there.
        (0.55, (0.0, 1.5), &[120, 120, 120, -360][..]),
        (0.1, (0.0, 1.45), &[120, 240, 480, 600, 600, -1800]),
        (0.2, (0.5, 0.9), &[120, 240, 360, -600, -360]),
        (0.1, (0.25, 0.0), &[-120, -240]),
    ] {
        let scene = Scene::new();
        that_tells(&scene, one, above, below);
        long_list(&scene, |_| false);
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert_eq!(scene.did(), turns(did), "{}", outcome.for_ai());
    }
    // Something else that scrolls has come to where the pointer is. Then only the screen tells.
    let scene = Scene::new();
    that_tells(&scene, 0.1, 0.0, 9.0);
    long_list(&scene, |w| w.did.len() == 5);
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    scene.leads_to(move |w, did| {
        tells(w, did);
        if w.did.len() >= 2 {
            w.pane = w.pane.map(|pane| Pane { left: 400, above: 0.0, below: 0.0, ..pane });
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", Some(600.0))]);
    assert_eq!(scene.did(), turns(&[120, 240, 240, 240, 240]), "{}", outcome.for_ai());
}

/// A list on a web page may only have the rows that can be seen, and makes new ones all the time. Now
/// and then nobody can tell what scrolls there, and at the next look it's the same list.
#[test]
fn a_list_that_doesnt_answer_once_is_still_known() {
    let scene = Scene::new();
    that_tells(&scene, 0.1, 0.0, 1.45);
    long_list(&scene, |_| false);
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    scene.leads_to(move |w, did| {
        tells(w, did);
        if w.did.len() == 2 {
            w.pane = None;
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert_eq!(scene.did(), turns(&[120, 240, 240, 480, 600, 600, -1800]), "{}", outcome.for_ai());
}

/// An app with much to do doesn't scroll at once, but it says that there is more.
#[test]
fn a_list_that_is_slow_isnt_taken_for_one_that_has_ended() {
    for (slow, found_after, did, says) in [
        // The third turn does it, or none of them.
        (1..2, 4, &[120, 240, 120, 240][..], "Scrolled to “Örebro”"),
        (1..9, 99, &[120, 240, 120, 120], "it says that there is more"),
    ] {
        let scene = Scene::new();
        that_tells(&scene, 0.1, 0.0, 9.0);
        long_list(&scene, move |w| w.did.len() == found_after);
        let mut tells = scene.pc.world().leads_to.take().unwrap();
        scene.leads_to(move |w, did| {
            if !slow.contains(&(w.did.len() - 1)) {
                tells(w, did);
            }
        });
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert_eq!(scene.did()[..did.len()], turns(did), "{:?} {}", scene.did(), outcome.for_ai());
        assert!(outcome.for_ai().contains(says) && !outcome.for_ai().contains("all the way"), "{}", outcome.for_ai());
    }
}

/// Looks for “Kund 39” or the like in a list with 60 rows, and clicks on it. Each turn of the wheel
/// shows in equal parts, so many milliseconds after it, and the app `tells` about that later still.
/// Returns the rows that were clicked, and what the AI got to know.
fn clicks_in_a_late_list(row: i32, glides: &'static [u64], tells: u64) -> (Vec<i32>, String) {
    // A row is 36 pixels high, a notch of the wheel is two of them, and 15 rows can be seen.
    const ROW: i32 = 36;
    const MOST: i32 = ROW * (60 - 15);
    let (scene, last) = (Scene::new(), glides[glides.len() - 1]);
    let part = |pixels: i32| f64::from(pixels) / f64::from(15 * ROW);
    let pane = move |top: i32| Pane { id: 0, left: 100, top: 200, width: 400, height: 15 * ROW, above: part(top), below: part(MOST - top) };
    scene.pc.world().pane = Some(pane(0));
    // How far it has gone, and how far it says that it has. And the rows that were clicked.
    let (gone, told, clicked) = (Arc::new(AtomicI32::new(0)), Arc::new(AtomicI32::new(0)), Arc::new(Mutex::new(Vec::new())));
    let says = told.clone();
    scene.finds(move |words, _, _| {
        let y = 200 + ROW * row + ROW / 2 - says.load(Ordering::SeqCst);
        if (200..740).contains(&y) { found(How::Name, words, (300, y)) } else { Answer::default() }
    });
    let got = clicked.clone();
    scene.leads_to(move |w, did| {
        if let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()) {
            let part = dy / 120 * 2 * ROW / glides.len() as i32;
            let goes = move |at: &AtomicI32| {
                let now = (at.load(Ordering::SeqCst) + part).clamp(0, MOST);
                at.store(now, Ordering::SeqCst);
                now
            };
            for shows in glides {
                let (gone, told) = (gone.clone(), told.clone());
                w.after(*shows, move |w| w.paint(0, [100, 200, 400, 540], (40 + goes(&gone) / 9 % 200) as u8));
                w.after(shows + tells, move |w| w.pane = Some(pane(goes(&told))));
            }
        } else if let Some((_, y)) = did.strip_prefix("click ").and_then(|at| at.split_once(',')) {
            // It gets there after the wheel, in an app that is late.
            let (gone, got, y) = (gone.clone(), got.clone(), y.parse::<i32>().unwrap());
            w.after(last, move |_| got.lock().unwrap().push((y - 200 + gone.load(Ordering::SeqCst)) / ROW));
        }
    });
    let there = Step { x: Some(120.0), y: Some(300.0), ..scroll_to(&format!("Kund {row}"), None) };
    let outcome = scene.does(vec![there, Step { x: None, y: None, ..click(&format!("Kund {row}"), 0.0, 0.0) }]);
    std::thread::sleep(Duration::from_millis(last + 100));
    drop(scene.pc.world());
    let clicked = clicked.lock().unwrap().clone();
    (clicked, format!("{:?} {}", scene.did(), outcome.for_ai()))
}

/// A busy app scrolls a while after the wheel has turned, and a busy browser is late to tell where its
/// rows are. In a real one, the click that came right after landed several rows further down. So Glide
/// waits until the list lies still.
#[test]
fn a_click_waits_until_the_list_lies_still() {
    const LISTS: [(&[u64], u64); 10] = [
        (&[0], 0),
        (&[700], 0),
        (&[0], 400),
        (&[300], 600),
        (&[60, 120, 180, 240], 0),
        (&[60, 120, 180, 240], 200),
        (&[300, 600], 0),
        (&[300, 600, 900], 0),
        (&[250, 500, 750], 200),
        // Only a little at first, so it looks as if a notch does very little.
        (&[60, 480, 490, 500, 510, 520, 530, 540], 0),
    ];
    let wrong: Vec<String> = std::thread::scope(|all| {
        let clicks = |(glides, tells): (&'static [u64], u64)| [24, 39].map(|row| all.spawn(move || {
            let (clicked, told) = clicks_in_a_late_list(row, glides, tells);
            (clicked != [row]).then(|| format!("{glides:?} and {tells} ms late: {clicked:?} for {row}. {told}"))
        }));
        let running: Vec<_> = LISTS.into_iter().flat_map(clicks).collect();
        running.into_iter().filter_map(|one| one.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Many lists get their next rows from a server when the end comes up.
#[test]
fn a_list_that_gets_more_rows_at_its_end_hasnt_ended() {
    let scene = Scene::new();
    // How far down it is, and how much there is above the end by now. There are four panes in all.
    let list = Arc::new(Mutex::new((0.0f64, 1.0f64)));
    let pane = |(above, all): (f64, f64)| Pane { id: 0, left: 30, top: 130, width: 340, height: 180, above, below: all - above };
    scene.pc.world().pane = Some(pane((0.0, 1.0)));
    let at = list.clone();
    long_list(&scene, move |_| at.lock().unwrap().0 > 2.5);
    let mut shade = 40;
    scene.leads_to(move |w, did| {
        let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<f64>().ok()) else { return };
        let mut now = list.lock().unwrap();
        now.0 = (now.0 + 0.2 * dy / 120.0).clamp(0.0, now.1);
        w.pane = Some(pane(*now));
        shade += 5;
        w.paint(0, [30, 130, 340, 180], shade);
        if now.0 == now.1 && now.1 < 4.0 {
            let list = list.clone();
            w.after(600, move |w| {
                let mut now = list.lock().unwrap();
                now.1 += 1.0;
                w.pane = Some(pane(*now));
            });
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Firefox doesn't tell how long a page is. It gets more rows all the same.
#[test]
fn a_page_that_doesnt_tell_may_get_more_rows_too() {
    let scene = Scene::new();
    let (at, end) = (Arc::new(AtomicI32::new(0)), Arc::new(AtomicI32::new(3)));
    let place = at.clone();
    long_list(&scene, move |_| place.load(Ordering::SeqCst) == 7);
    scene.leads_to(move |w, _| {
        let (from, most) = (at.load(Ordering::SeqCst), end.load(Ordering::SeqCst));
        if from == most {
            return;
        }
        at.store(from + 1, Ordering::SeqCst);
        w.paint(0, [30, 130, 340, 240], (130 + 10 * from) as u8);
        if from + 1 == most {
            let end = end.clone();
            w.after(700, move |_| end.store(most + 3, Ordering::SeqCst));
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// An app that had something else to do for a moment does several turns at once after that. That says
/// nothing about how far the next ones go.
#[test]
fn a_list_that_was_slow_once_goes_on_as_fast_as_before() {
    let scene = Scene::new();
    let place = that_tells(&scene, 0.1, 0.0, 14.0);
    long_list(&scene, move |_| (6.0..7.0).contains(&*place.lock().unwrap()));
    let tells = Arc::new(Mutex::new(scene.pc.world().leads_to.take().unwrap()));
    let mut free: Option<Instant> = None;
    scene.leads_to(move |w, did| match w.did.len() {
        6 | 7 => {
            let free = *free.get_or_insert(Instant::now() + Duration::from_millis(1500));
            let (tells, did) = (tells.clone(), did.to_string());
            w.after(free.saturating_duration_since(Instant::now()).as_millis() as u64, move |w| (tells.lock().unwrap())(w, &did));
        }
        _ => (tells.lock().unwrap())(w, did),
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(scene.did().len() <= 16, "{} turns: {:?} {}", scene.did().len(), scene.did(), outcome.for_ai());
}

/// The page itself says that it stands still. It may have a list that it draws by itself, or else
/// the wheel is over a map or a film, and then it isn't turned for long. In a real browser, the box
/// that such a list is in says that it soon ends, and then that it has.
#[test]
fn something_on_a_page_may_take_the_wheel() {
    // A PC that has much else to do gets 15 to 20 turns done before it gives up.
    for (below, shows_after, most, says) in [
        (9.0, 1, 1, "Scrolled to “Örebro”"),
        (9.0, 12, 12, "Scrolled to “Örebro”"),
        (0.06, 12, 12, "Scrolled to “Örebro”"),
        (9.0, 999, 40, "If it’s a map or a film, give x and y beside it"),
    ] {
        let scene = Scene::new();
        that_tells(&scene, 0.1, 0.0, below);
        let looks = Arc::new(AtomicI32::new(0));
        let looked = looks.clone();
        long_list(&scene, move |w| {
            let shows = w.did.len() >= shows_after;
            looked.fetch_add(shows.into(), Ordering::SeqCst);
            shows
        });
        let mut shade = 0u8;
        scene.leads_to(move |w, _| {
            shade = shade.wrapping_add(40);
            w.paint(0, [100, 130, 700, 500], shade);
            if below < 1.0 {
                w.pane = w.pane.map(|pane| Pane { below: 0.0, ..pane });
            }
        });
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert!(scene.did().len() <= most && outcome.for_ai().contains(says), "{} {}", scene.did().len(), outcome.for_ai());
        // By then it's known that the page stands still, so nobody waits for that.
        let looks = looks.load(Ordering::SeqCst);
        assert!(shows_after < 12 || looks <= 6, "{looks} looks");
    }
}

/// A list that the page draws by itself comes to where the pointer is, and takes the wheel until it
/// has ended. The page stands still meanwhile, but it isn't too busy to tell. And when it's at its top,
/// there may still be more further up in the list.
#[test]
fn a_list_on_the_way_may_take_the_wheel_for_a_while() {
    for (page, row, wanted, says) in [(0.25, 0, 99, "doesn’t scroll any further"), (0.0, 5, 2, "Scrolled to “Örebro”")] {
        let scene = Scene::new();
        let place = that_tells(&scene, 0.1, 0.0, 6.0);
        let mut tells = scene.pc.world().leads_to.take().unwrap();
        let row = Arc::new(AtomicI32::new(row));
        let at = row.clone();
        long_list(&scene, move |_| at.load(Ordering::SeqCst) == wanted);
        scene.leads_to(move |w, did| {
            let dy = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()).unwrap_or(0);
            for _ in 0..dy.abs() / 120 {
                let there = *place.lock().unwrap() >= page;
                match row.load(Ordering::SeqCst) + dy.signum() {
                    next if there && (0..=8).contains(&next) => {
                        row.store(next, Ordering::SeqCst);
                        w.paint(0, [30, 130, 900, 900], 200 + 5 * next as u8);
                    }
                    next if there && next > 8 => {}
                    _ => tells(w, &format!("scroll {}", 120 * dy.signum())),
                }
            }
        });
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert!(outcome.for_ai().contains(says), "{:?} {}", scene.did(), outcome.for_ai());
    }
}

/// Something may lie over the list for a while and take the first turns. After that, no row goes by
/// without a look.
#[test]
fn turns_that_were_lost_dont_make_it_pass_over_rows() {
    let scene = Scene::new();
    // There is only room for one notch at a time.
    let (_, missed) = that_tells_what_was_missed(&scene, 0.9, 0.0, 6.0);
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    scene.leads_to(move |w, did| if w.did.len() > 2 { tells(w, did) });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(missed() < 0.91, "{}: {:?} {}", missed(), scene.did(), outcome.for_ai());
}

/// A list glides, so there may be more to come of a turn when Glide looks. Or another list has taken
/// some of it. The next one isn't larger because of that, or rows would go by without a look.
#[test]
fn half_a_turn_doesnt_make_the_next_one_larger() {
    for comes_later in [true, false] {
        let scene = Scene::new();
        let (_, missed) = that_tells_what_was_missed(&scene, 0.28, 0.0, 9.0);
        let tells = Arc::new(Mutex::new(scene.pc.world().leads_to.take().unwrap()));
        scene.leads_to(move |w, did| {
            let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()) else { return };
            let half = if w.did.len() == 4 { dy / 2 } else { 0 };
            (tells.lock().unwrap())(w, &format!("scroll {}", dy - half));
            if half != 0 && comes_later {
                let tells = tells.clone();
                w.after(260, move |w| (tells.lock().unwrap())(w, &format!("scroll {half}")));
            }
        });
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert!(missed() < 0.91, "{comes_later}, {}: {:?} {}", missed(), scene.did(), outcome.for_ai());
    }
}

/// Something else takes half of several turns, and it looks as if a notch does less than it does. Then
/// a turn goes too far when it gets all of it again, and so does the way back. Glide turns back to what
/// went by, or tells that one notch is too much.
#[test]
fn no_row_goes_by_without_a_look_or_a_word() {
    let takes_half = |scene: &Scene, place: Arc<Mutex<f64>>, from: f64, to: f64| {
        let mut tells = scene.pc.world().leads_to.take().unwrap();
        scene.leads_to(move |w, did| {
            let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()) else { return };
            let half = dy > 0 && (from..to).contains(&*place.lock().unwrap());
            tells(w, &format!("scroll {}", if half { dy / 2 } else { dy }));
        });
    };
    for (one, above, half_from, half_to) in [(0.28, 0.0, 1.0, 3.0), (0.2, 2.0, 4.0, 9.0)] {
        let scene = Scene::new();
        let (place, missed) = that_tells_what_was_missed(&scene, one, above, 5.0);
        takes_half(&scene, place, half_from, half_to);
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert!(missed() < 0.91, "{one}, {}: {:?} {}", missed(), scene.did(), outcome.for_ai());
        assert!(!outcome.for_ai().contains("without a look"), "{one}: {:?} {}", scene.did(), outcome.for_ai());
        let did: Vec<i32> = scene.did().iter().filter_map(|did| did.strip_prefix("scroll ")?.parse().ok()).collect();
        let longest = did.iter().min().unwrap();
        let down: i32 = did.iter().take_while(|dy| *dy != longest).sum();
        assert!(-longest <= down, "it went {longest} after {down}: {did:?}");
    }

    // The words are where it comes to when it goes too far back, and then it stays there.
    let scene = Scene::new();
    let place = that_tells(&scene, 0.2, 2.0, 5.0);
    let at = place.clone();
    long_list(&scene, move |_| *at.lock().unwrap() < 0.5);
    takes_half(&scene, place, 4.0, 9.0);
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert_eq!(scene.did().iter().filter(|did| did.starts_with("scroll -")).count(), 1, "{:?} {}", scene.did(), outcome.for_ai());

    let scene = Scene::new();
    let (_, missed) = that_tells_what_was_missed(&scene, 1.3, 0.0, 5.0);
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(missed() > 1.0 && outcome.for_ai().contains("rows may have gone by without a look"), "{}: {:?} {}", missed(), scene.did(), outcome.for_ai());
}

/// On the way back it glides for longer, and that says nothing about how far a notch goes.
#[test]
fn a_long_way_back_takes_a_while() {
    let scene = Scene::new();
    let place = that_tells(&scene, 0.2, 3.0, 2.4);
    long_list(&scene, move |_| *place.lock().unwrap() < 0.7);
    let tells = Arc::new(Mutex::new(scene.pc.world().leads_to.take().unwrap()));
    scene.leads_to(move |w, did| {
        let dy = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()).unwrap_or(0);
        let parts = if dy < -600 { 8 } else { 1 };
        for n in 0..parts {
            let tells = tells.clone();
            w.after(90 * n, move |w| (tells.lock().unwrap())(w, &format!("scroll {}", dy / parts as i32)));
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert_eq!(scene.did(), turns(&[120, 240, 360, 360, 360, -1440, -360, -360, -360, -360]), "{}", outcome.for_ai());
}

/// “Läser in…” lies over the list for a moment, and nobody can tell what scrolls there. The same
/// words are in another list beside it.
#[test]
fn words_beside_a_list_that_is_covered_dont_count() {
    let scene = Scene::new();
    let place = that_tells(&scene, 0.2, 0.0, 6.0);
    let pc = scene.pc.clone();
    scene.finds(move |words, _, _| match (pc.world().pane, *place.lock().unwrap()) {
        _ if words != "Örebro" => nothing(),
        (None, _) => found(How::Name, words, (900, 230)),
        (_, above) if (3.0..4.0).contains(&above) => found(How::Name, words, (250, 230)),
        _ => nothing(),
    });
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    scene.leads_to(move |w, did| {
        tells(w, did);
        if w.did.len() == 3 {
            let its = w.pane.take();
            w.after(1500, move |w| w.pane = its);
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None), Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) }]);
    assert_eq!(scene.did().last().map(String::as_str), Some("click 250,230"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The page is busy for a second just as the row comes up. A browser may then know the new rows, but
/// tell where they would have been before the wheel turned, and it does so twice.
#[test]
fn a_row_isnt_clicked_where_it_was_before_the_page_got_busy() {
    for (busy_for, last, says) in [(1600, "click 250,200", "Clicked “Örebro”"), (9000, "scroll 360", "too slow to tell")] {
        let scene = Scene::new();
        that_tells(&scene, 0.2, 0.0, 6.0);
        let busy = Arc::new(AtomicBool::new(false));
        let (pc, is_busy) = (scene.pc.clone(), busy.clone());
        scene.finds(move |words, _, _| match pc.world().did.iter().filter(|did| did.starts_with("scroll")).count() {
            4.. if words == "Örebro" => found(How::Name, words, (250, if is_busy.load(Ordering::SeqCst) { 290 } else { 200 })),
            _ => nothing(),
        });
        let mut tells = scene.pc.world().leads_to.take().unwrap();
        scene.leads_to(move |w, did| {
            let before = w.pane;
            tells(w, did);
            if w.did.len() == 4 {
                let now = std::mem::replace(&mut w.pane, before);
                busy.store(true, Ordering::SeqCst);
                let busy = busy.clone();
                w.after(busy_for, move |w| {
                    w.pane = now;
                    busy.store(false, Ordering::SeqCst);
                });
            }
        });
        let outcome = scene.does(vec![scroll_to("Örebro", None), Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) }]);
        assert_eq!(scene.did().last().map(String::as_str), Some(last), "{:?} {}", scene.did(), outcome.for_ai());
        assert!(outcome.for_ai().contains(says), "{}", outcome.for_ai());
    }
}

/// An app that has just started is late to scroll at first, and it doesn't tell about its lists.
#[test]
fn an_app_that_is_late_at_first_hasnt_ended() {
    let scene = Scene::new();
    let place = Arc::new(AtomicI32::new(0));
    let at = place.clone();
    long_list(&scene, move |_| at.load(Ordering::SeqCst) == 6);
    scene.leads_to(move |w, did| {
        let way = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<i32>().ok()).unwrap_or(0) / 120;
        let place = place.clone();
        w.after(if w.did.len() == 1 { 900 } else { 0 }, move |w| {
            let now = (place.load(Ordering::SeqCst) + way).clamp(0, 9);
            if place.swap(now, Ordering::SeqCst) != now {
                w.paint(0, [30, 130, 340, 240], (120 + 10 * now) as u8);
            }
        });
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// A server may take longer than Glide waits. The AI gets to know that there is more by now.
#[test]
fn a_list_that_got_more_rows_later_is_told_about() {
    let scene = Scene::new();
    let mut tells = {
        that_tells(&scene, 0.2, 0.0, 1.0);
        scene.pc.world().leads_to.take().unwrap()
    };
    long_list(&scene, |_| false);
    let mut more = 0.0;
    scene.leads_to(move |w, did| {
        tells(w, did);
        let Some(pane) = w.pane.as_mut() else { return };
        if pane.below == 0.0 {
            w.after(1500, |w| w.pane = w.pane.map(|pane| Pane { below: pane.below + 3.0, ..pane }));
            more = 3.0;
        } else {
            pane.below += more;
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().contains("it has got more rows since"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The app is busy for so long that Glide turns the wheel again, and then it does both turns at once.
/// That is more than what shows, so Glide goes back to look at what went by.
#[test]
fn rows_that_two_turns_went_past_are_looked_at() {
    let scene = Scene::new();
    let place = that_tells(&scene, 0.23, 0.0, 6.0);
    let at = place.clone();
    // It's only in view between where the third turn ends and where the two after that do.
    long_list(&scene, move |_| (1.4..2.28).contains(&*at.lock().unwrap()));
    let tells = Arc::new(Mutex::new(scene.pc.world().leads_to.take().unwrap()));
    let mut free: Option<Instant> = None;
    scene.leads_to(move |w, did| match w.did.len() {
        4 | 5 => {
            let free = *free.get_or_insert(Instant::now() + Duration::from_millis(1400));
            let (tells, did) = (tells.clone(), did.to_string());
            w.after(free.saturating_duration_since(Instant::now()).as_millis() as u64, move |w| (tells.lock().unwrap())(w, &did));
        }
        _ => (tells.lock().unwrap())(w, did),
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{} {:?} {}", place.lock().unwrap(), scene.did(), outcome.for_ai());
}

/// Each time more rows come, the turn before that was a short one. So the way back is as far as the
/// list has gone, and not as far as the wheel has turned. The row is just above where it began.
#[test]
fn the_way_back_is_no_longer_than_the_list_has_gone() {
    let scene = Scene::new();
    // How far down it is, and how much there is above the end by now.
    let list = Arc::new(Mutex::new((3.0f64, 4.1f64)));
    let pane = |(above, all): (f64, f64)| Pane { id: 0, left: 30, top: 130, width: 340, height: 340, above, below: all - above };
    scene.pc.world().pane = Some(pane((3.0, 4.1)));
    let at = list.clone();
    long_list(&scene, move |_| (1.95..2.95).contains(&at.lock().unwrap().0));
    let mut shade = 40;
    scene.leads_to(move |w, did| {
        let Some(dy) = did.strip_prefix("scroll ").and_then(|dy| dy.parse::<f64>().ok()) else { return };
        let mut now = list.lock().unwrap();
        now.0 = (now.0 + 0.2 * dy / 120.0).clamp(0.0, now.1);
        w.pane = Some(pane(*now));
        shade += 5;
        w.paint(0, [30, 130, 340, 340], shade);
        if now.0 == now.1 && now.1 < 7.0 {
            let list = list.clone();
            w.after(300, move |w| {
                let mut now = list.lock().unwrap();
                now.1 += 0.31;
                w.pane = Some(pane(*now));
            });
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// They press Ctrl and Space to talk to Glide in the middle of it. Ctrl comes first, and with that
/// the wheel makes a page larger or smaller.
#[test]
fn the_wheel_never_turns_with_ctrl_held() {
    let scene = Scene::new();
    let place = that_tells(&scene, 0.1, 0.0, 6.0);
    long_list(&scene, move |_| *place.lock().unwrap() > 4.0);
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    let zoomed = Arc::new(AtomicI32::new(0));
    let zooms = zoomed.clone();
    scene.leads_to(move |w, did| {
        if w.did.len() == 1 {
            for (ms, holds) in [(200, true), (500, false), (700, true), (1000, false)] {
                w.after(ms, move |w| w.holds = holds);
            }
        }
        if w.holds && did.starts_with("scroll") {
            zooms.fetch_add(1, Ordering::SeqCst);
        }
        tells(w, did);
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert_eq!(zoomed.load(Ordering::SeqCst), 0, "{:?} {}", scene.did(), outcome.for_ai());
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());

    // It comes just as the pointer has got there.
    let scene = Scene::new();
    let (pc, there) = (scene.pc.clone(), (256, 288));
    let presses = std::thread::spawn(move || {
        while pc.world().pointer != there {
            std::thread::sleep(Duration::from_millis(1));
        }
        pc.world().holds = true;
        std::thread::sleep(Duration::from_millis(150));
        pc.world().holds = false;
    });
    scene.leads_to(|w, _| assert!(!w.holds));
    let outcome = scene.does(vec![Step { x: Some(100.0), y: Some(200.0), ..scroll(600.0) }]);
    presses.join().unwrap();
    assert_eq!(scene.did(), ["scroll 600"], "{}", outcome.for_ai());

    // Someone who goes on holding it does something else.
    let scene = Scene::new();
    scene.pc.world().holds = true;
    let outcome = scene.does(vec![scroll(600.0), press("enter")]);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("used the mouse or the keyboard themselves"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The words come up while the list still moves, and then they are gone.
#[test]
fn what_only_went_by_is_told_and_never_clicked() {
    let scene = Scene::new();
    that_tells(&scene, 0.1, 0.0, 9.0);
    long_list(&scene, |w| w.empty > 0.0);
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    scene.leads_to(move |w, did| {
        tells(w, did);
        if w.did.len() == 3 {
            w.empty = 0.1;
            w.after(200, |w| w.empty = 0.0);
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None), click("Örebro", 100.0, 200.0)]);
    assert!(scene.did() == turns(&[120, 240, 480]) && outcome.for_ai().contains("the list went on past it"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The heading above a list may get smaller as soon as someone scrolls, and the list gets that room.
/// Another list may come to the very same place, and then only the screen tells how far it goes.
#[test]
fn a_list_that_gets_more_room_is_still_known() {
    for (id, did) in [(7, &[120, 240, 480, 600, 600, 600, 600][..]), (8, &[120, 120, 120, 120, 120])] {
        let scene = Scene::new();
        that_tells(&scene, 0.1, 0.0, 9.0);
        let first = scene.pc.world().pane.map(|pane| Pane { id: 7, ..pane });
        scene.pc.world().pane = first;
        long_list(&scene, move |w| w.did.len() == did.len());
        let mut tells = scene.pc.world().leads_to.take().unwrap();
        scene.leads_to(move |w, did| {
            tells(w, did);
            let now = |pane| if id == 7 { Pane { top: 80, height: 390, ..pane } } else { pane };
            w.pane = w.pane.map(|pane| Pane { id, ..now(pane) });
        });
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        assert_eq!(scene.did(), turns(did), "{}", outcome.for_ai());
    }
}

/// Many lists on the web show empty rows while they scroll, and what they say comes a moment later.
#[test]
fn rows_that_get_their_words_late_arent_passed_over() {
    let scene = Scene::new();
    let place = that_tells(&scene, 0.2, 0.0, 6.0);
    let mut tells = scene.pc.world().leads_to.take().unwrap();
    scene.leads_to(move |w, did| {
        tells(w, did);
        w.empty = 1.0;
        let turn = w.did.len();
        w.after(400, move |w| if w.did.len() == turn { w.empty = 0.1 });
    });
    long_list(&scene, move |w| w.empty < 0.2 && (3.0..4.0).contains(&*place.lock().unwrap()));
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    assert!(outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());

    // Pictures without a word never get any, and nobody waits for that more than twice.
    let scene = Scene::new();
    that_tells(&scene, 0.1, 0.0, 6.0);
    scene.pc.world().empty = 1.0;
    let looks = Arc::new(AtomicI32::new(0));
    let looked = looks.clone();
    long_list(&scene, move |_| {
        looked.fetch_add(1, Ordering::SeqCst);
        false
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None)]);
    let (turns, looks) = (scene.did().len(), looks.load(Ordering::SeqCst));
    assert!(looks < 60, "{looks} looks and {turns} turns: {}", outcome.for_ai());
    assert!(outcome.for_ai().contains("never came up, and some of it had nothing to read yet when it went by"), "{}", outcome.for_ai());
}

/// It isn't in the list, so nothing is clicked. The AI hears how far Glide has looked.
#[test]
fn what_never_shows_is_told() {
    for (dy, (up, down), did, says) in [
        // Down first, and then from where it began and up. Once more at each end, since the app may
        // be late, or get more rows there.
        (None, (1, 3), &[120, 120, 120, 120, 120, -240, -120, -120, -120, -120][..], "Scrolled all the way down and up, but “Örebro” never came up"),
        (Some(-600.0), (1, 2), &[-120, -120, -120, 120, 120, 120, 120, 120], "Scrolled all the way down and up, but “Örebro” never came up"),
        (None, (0, 0), &[120, -120], "nothing scrolls there. Give x and y"),
    ] {
        let scene = Scene::new();
        long_list(&scene, |_| false);
        that_scrolls(&scene, up, down);
        let outcome = scene.does(vec![scroll_to("Örebro", dy), click("Örebro", 100.0, 200.0)]);
        assert_eq!(scene.did(), turns(did), "{}", outcome.for_ai());
        assert!(outcome.for_ai().contains(says), "{}", outcome.for_ai());
    }
}

/// The AI doesn't know which way it is.
#[test]
fn what_is_further_up_is_found_too() {
    let scene = Scene::new();
    let place = that_scrolls(&scene, 5, 1);
    long_list(&scene, move |_| place.load(Ordering::SeqCst) == -2);
    let outcome = scene.does(vec![scroll_to("Örebro", None), click("Örebro", 100.0, 200.0)]);
    let did = [turns(&[120, 120, 120, -120, -120, -120]), vec!["click 250,430".into()]].concat();
    assert_eq!(scene.did(), did, "{}", outcome.for_ai());
}

/// A film goes on beside the list, and the list is at its end.
#[test]
fn a_film_is_no_list_that_scrolls() {
    let scene = Scene::new();
    long_list(&scene, |_| false);
    that_scrolls(&scene, 0, 1);
    scene.pc.world().film = Some((0, [1500, 800, 640, 360]));
    let outcome = scene.does(vec![scroll_to("Örebro", Some(600.0))]);
    assert_eq!(scene.did(), turns(&[120, 120, 120, -120, -120, -120]), "{}", outcome.for_ai());

    // A page that glides may take a while to come to rest, and nothing is written where the
    // pointer is.
    let scene = Scene::new();
    long_list(&scene, |w| w.did.len() == 3);
    let mut shade = 40;
    scene.leads_to(move |w, _| {
        for ms in [50, 130, 210, 290, 370] {
            shade += 10;
            let now = shade;
            w.after(ms, move |w| w.paint(0, [900, 130, 340, 240], now));
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", Some(600.0))]);
    assert!(scene.did().len() == 3 && outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Nobody can tell whether it's there, so Glide doesn't go past it.
#[test]
fn an_app_that_is_too_slow_isnt_scrolled_far() {
    let scene = Scene::new();
    scene.finds(|_, _, _| Answer { too_slow: true, ..Default::default() });
    let mut n = 0;
    scene.leads_to(move |w, _| {
        n += 1;
        w.paint(0, [30, 130, 340, 240], 40 + 20 * n);
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None), press("enter")]);
    assert_eq!(scene.did(), turns(&[120]), "{}", outcome.for_ai());
    assert!(outcome.for_ai().contains("too slow to tell"), "{}", outcome.for_ai());
}

/// Many programs draw their lists by themselves, and tell nothing about them. But anyone can see how far
/// one has gone. So Glide doesn't take one notch at a time there either, and still no row goes by.
#[test]
fn a_list_that_tells_nothing_shows_how_far_it_goes() {
    for (notch, parts, rows, wanted, did) in [
        (60, 1, 100, 80, &[120, 240, 480, 600, 600, 600, 600, 600][..]),
        // It glides, and all of that counts.
        (60, 8, 100, 80, &[120, 240, 480, 600, 600, 600, 600, 600]),
        // There is only room for one notch at a time.
        (300, 1, 100, 40, &[120, 120, 120]),
        // It's further up, and there is nothing after the last row.
        (90, 1, 40, 99, &[120, 240, 480, 480]),
    ] {
        let scene = Scene::new();
        that_only_shows(&scene, notch, rows, wanted, parts);
        let outcome = scene.does(vec![scroll_to("Örebro", None), Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) }]);
        let all = scene.did();
        assert_eq!(all[..did.len()], turns(did), "{notch} in {parts}: {all:?} {}", outcome.for_ai());
        if wanted < rows {
            assert!(all.len() == did.len() + 1 && all.last().unwrap().starts_with("click 100,"), "{all:?} {}", outcome.for_ai());
        } else {
            assert!(outcome.for_ai().contains("all the way down and up"), "{all:?} {}", outcome.for_ai());
        }
    }
}

/// How many milliseconds a program needs for a notch: which turn of the wheel it is, and which notch of that.
type Takes = fn(usize, i32) -> u64;

/// How each notch of a turn shows in a list that the program draws by itself.
const LATE_NOTCHES: [(&str, Takes); 9] = [
    ("at once", |_, _| 0),
    ("each 100 ms", |_, _| 100),
    ("each 300 ms", |_, _| 300),
    ("the first at once, and then each 400 ms", |_, n| if n == 0 { 0 } else { 400 }),
    ("half of the fourth turn half a second late", |turn, n| if turn == 4 && n == 1 { 500 } else { 0 }),
    ("the fourth turn a second late", |turn, n| if turn == 4 && n == 0 { 1000 } else { 0 }),
    ("the seventh turn 0.8 s late", |turn, n| if turn == 7 && n == 0 { 800 } else { 0 }),
    ("the seventh turn 0.9 s late", |turn, n| if turn == 7 && n == 0 { 900 } else { 0 }),
    ("half of the seventh turn 1.5 s late", |turn, n| if turn == 7 && n == 1 { 1500 } else { 0 }),
];

/// Nobody but the screen tells how far such a list has gone, and what else changes there says nothing.
#[test]
fn no_row_goes_by_in_a_list_that_only_shows() {
    let wrong: Vec<String> = std::thread::scope(|all| {
        let looks = |high: i32, notch: i32, (what, takes): (&'static str, Takes)| all.spawn(move || {
            let scene = Scene::new();
            let (_, missed) = that_takes_its_time(&scene, high, notch, 200, takes);
            let told = scene.does(vec![scroll_to("Örebro", None)]).for_ai();
            (missed() > 1.0 && !told.contains("without a look")).then(|| format!("{high} high, a notch is {notch}, {what}: {:.2} apart. {:?} {told}", missed(), scene.did()))
        });
        let lists = [(220, 100), (300, 90), (540, 78), (540, 190)];
        let running: Vec<_> = lists.into_iter().flat_map(|(high, notch)| LATE_NOTCHES.map(|kind| looks(high, notch, kind))).collect();
        running.into_iter().filter_map(|one| one.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

#[test]
fn a_click_waits_for_every_notch_of_a_list_that_only_shows() {
    let wrong: Vec<String> = std::thread::scope(|all| {
        let clicks = |(what, takes): (&'static str, Takes)| [25, 38, 47].map(|row| all.spawn(move || {
            let scene = Scene::new();
            let (clicked, _) = that_takes_its_time(&scene, 540, 60, row, takes);
            let told = scene.does(vec![scroll_to("Örebro", None), Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) }]).for_ai();
            std::thread::sleep(Duration::from_millis(2500));
            drop(scene.pc.world());
            let clicked = clicked.lock().unwrap().clone();
            (clicked != [row]).then(|| format!("{what}: {clicked:?} for {row}. {:?} {told}", scene.did()))
        }));
        let running: Vec<_> = LATE_NOTCHES.into_iter().flat_map(clicks).collect();
        running.into_iter().filter_map(|one| one.join().unwrap()).collect()
    });
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// Something further down in the window that never stands still, such as a film. How far the list goes
/// can't be told then, but that is no reason to wait after each turn.
#[test]
fn a_film_below_a_list_takes_no_time() {
    let scene = Scene::new();
    let place = that_scrolls(&scene, 0, 900);
    long_list(&scene, |_| false);
    scene.pc.world().film = Some((0, [100, 900, 240, 200]));
    let told = scene.does(vec![scroll_to("Örebro", None)]).for_ai();
    let notches = place.load(Ordering::SeqCst);
    assert!(notches > 40, "{notches} notches. {told}");
}

/// Nobody waits for ever. The AI hears that there is more, and may ask Glide to go on.
#[test]
fn a_long_list_is_looked_through_for_a_while() {
    let looks = |tells: bool| {
        let scene = Scene::new();
        if tells {
            that_tells(&scene, 0.1, 0.0, 900.0);
        } else {
            that_scrolls(&scene, 0, 900);
        }
        long_list(&scene, |_| false);
        let began = Instant::now();
        let outcome = scene.does(vec![scroll_to("Örebro", None)]);
        (began.elapsed().as_secs(), outcome.for_ai())
    };
    let [told, untold] = std::thread::scope(|all| [true, false].map(|tells| all.spawn(move || looks(tells))).map(|one| one.join().unwrap()));
    assert!((15..18).contains(&told.0) && told.1.contains("There is more further down"), "{told:?}");
    assert!((15..18).contains(&untold.0) && untold.1.contains("There may be more further down"), "{untold:?}");
}

/// “Stopp” ends it at once.
#[test]
fn a_long_page_is_only_scrolled_until_stop() {
    let scene = Scene::new();
    long_list(&scene, |_| false);
    let (cancel, mut n) = (scene.desk.cancel.clone(), 0);
    scene.leads_to(move |w, _| {
        n += 1;
        w.paint(0, [30, 130, 340, 240], 40 + 20 * n);
        if n == 2 {
            cancel.store(true, Ordering::SeqCst);
        }
    });
    let ended = scene.desk.carry_out(&scene.cfg, &scene.group(vec![scroll_to("Örebro", None)]));
    assert!(matches!(ended, Err(Ended::Stopped)) && scene.did().len() == 2, "{:?}", scene.did());
}

/// A live AI scrolled twice, and then it clicked on Örebro between two towns on N and S, where
/// it ought to be. It gets to see where it is, and nothing is clicked before that.
#[test]
fn what_the_ai_takes_for_granted_is_shown_first() {
    for mut scene in [Scene::new(), Scene::careful()] {
        long_list(&scene, |w| w.did.iter().any(|did| did == "show Örebro"));
        scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 40)));
        scene.cfg.review = ReviewMode::Never;
        let outcome = scene.does(vec![click("Örebro", 101.0, 208.0)]);
        assert_eq!(scene.did(), ["show Örebro"], "{}", outcome.for_ai());
        assert!(outcome.for_ai().contains("Glide has scrolled to it"), "{}", outcome.for_ai());
        assert!(outcome.closer.is_some_and(|(_, area)| area.is_none()), "the AI has to see all of the screen again");
        let outcome = scene.does(vec![click("Örebro", 98.0, 299.0)]);
        assert_eq!(scene.did(), ["show Örebro", "click 250,430"], "{}", outcome.for_ai());
    }
}

/// “Klicka på Redigera för Örjan Ek”, and his row is further down. There is a “Redigera” on every
/// row that can be seen, and one that can't be seen may be anyone's.
#[test]
fn the_row_of_a_button_is_scrolled_to() {
    let scene = Scene::new();
    let edits = || Step { beside: Some("Örjan Ek".into()), ..click("Redigera", 500.0, 300.0) };
    let pc = scene.pc.clone();
    scene.finds(move |words, _, _| match (words, pc.world().did.is_empty()) {
        ("Redigera", true) => Answer { several: 8, ..Default::default() },
        ("Redigera", false) => found(How::Name, "Redigera", (1300, 700)),
        _ => Answer::default(),
    });
    for (name, _) in [("Redigera", 0), ("Örjan Ek", 1)] {
        scene.pc.world().further_down.insert(name.into(), Box::new(|w| w.paint(0, [30, 130, 1900, 900], 40)));
    }
    let outcome = scene.does(vec![edits()]);
    assert_eq!(scene.did(), ["go to Örjan Ek"], "{}", outcome.for_ai());
    assert!(outcome.for_ai().contains("“Örjan Ek” wasn’t on the screen"), "{}", outcome.for_ai());
    assert_eq!(scene.does(vec![edits()]).done.len(), 1);

    // His row can be seen, and his name is somewhere else, too.
    let scene = Scene::new();
    scene.finds(|words, _, _| match words {
        "Redigera" => Answer { several: 8, ..Default::default() },
        _ => found(How::Name, words, (300, 700)),
    });
    scene.pc.world().further_down.insert("Örjan Ek".into(), Box::new(|_| {}));
    let outcome = scene.does(vec![edits()]);
    assert!(scene.did().is_empty() && outcome.closer.is_some_and(|(_, area)| area.is_some()), "{:?}", scene.did());

    // So it can when more stands on the row than that.
    scene.finds(|words, _, _| match words {
        "Redigera" => Answer { several: 8, ..Default::default() },
        _ => found(How::Like, "Örjan Ek, ny sedan i går", (300, 700)),
    });
    scene.does(vec![edits()]);
    assert!(scene.did().is_empty(), "{:?}", scene.did());
}

/// It has looked again already, or been there, and what it means may be called something else.
#[test]
fn nothing_scrolls_twice_for_the_same_click() {
    let scene = Scene::new();
    long_list(&scene, |_| false);
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|_| {}));
    let group = || scene.group(vec![click("Örebro", 101.0, 208.0)]);
    for group in [Group { look: Look::Again, ..group() }, Group { brought_on: vec!["Örebro".into()], ..group() }] {
        let outcome = scene.carries_out(group);
        assert!(scene.did().is_empty() && outcome.closer.is_some_and(|(_, area)| area.is_some()), "{:?}", scene.did());
    }
    let outcome = scene.carries_out(Group { brought_on: vec!["Skövde".into()], ..group() });
    assert!(scene.did() == ["show Örebro"] && outcome.brought_on.as_deref() == Some("Örebro"), "{:?}", scene.did());
}

/// “Nästa” is an arrow on a picture, called “Visa nästa bild”. Further down on the page is a link
/// that says just “Nästa”, and leads to the next page.
#[test]
fn nothing_scrolls_away_from_an_arrow_with_another_name() {
    let scene = Scene::new();
    scene.finds(|_, at, _| at.map_or_else(nothing, |at| found(How::Other, "Visa nästa bild", at)));
    scene.pc.world().further_down.insert("Nästa".into(), Box::new(|w| w.paint(0, [0, 0, 2560, 1400], 40)));
    let outcome = scene.does(vec![click("Nästa", 900.0, 400.0)]);
    assert!(scene.did().is_empty() && outcome.closer.as_ref().is_some_and(|(_, area)| area.is_some()), "{:?} {}", scene.did(), outcome.for_ai());
}

/// What it points at is called almost that, and that's what it saw.
#[test]
fn nothing_scrolls_away_from_what_is_almost_the_same() {
    let scene = Scene::new();
    scene.finds(|_, at, _| at.map_or_else(Answer::default, |at| found(How::Like, "Örebro län", at)));
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|_| {}));
    let outcome = scene.does(vec![click("Örebro", 100.0, 200.0)]);
    assert_eq!(scene.did(), ["click 256,288"], "{}", outcome.for_ai());

    // Or there are several, and it has to say which one.
    scene.finds(|_, _, _| Answer { several: 3, ..Default::default() });
    let outcome = scene.does(vec![click("Örebro", 100.0, 200.0)]);
    assert!(scene.did().len() == 1 && outcome.for_ai().contains("there are 3 of them"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// “Klicka på Arkiv och sedan på Örebro”. The menu comes first, and is where the AI saw it.
#[test]
fn nothing_scrolls_before_the_steps_that_come_first() {
    let mut scene = Scene::careful();
    scene.cfg.review = ReviewMode::Never;
    scene.finds(|words, at, _| match (words, at) {
        ("Arkiv", Some(at)) => found(How::Name, "Arkiv", at),
        _ => Answer::default(),
    });
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 40)));
    let outcome = scene.does(vec![click("Arkiv", 500.0, 500.0), click("Örebro", 101.0, 208.0)]);
    assert_eq!(scene.did(), ["click 1280,720"], "{}", outcome.for_ai());

    // “Vänta tills rapporten är klar och klicka på Öppna”. An older one further down has one, too.
    let scene = Scene::careful();
    let began = Instant::now();
    scene.finds(move |words, at, _| match words {
        "Klar" if began.elapsed() > Duration::from_millis(500) => found(How::Name, words, at.unwrap_or_default()),
        _ => nothing(),
    });
    scene.pc.world().further_down.insert("Öppna".into(), Box::new(|_| {}));
    let waits = Step { action: "wait".into(), target: Some("Klar".into()), seconds: Some(5), ..write("") };
    let outcome = scene.does(vec![waits, click("Öppna", 500.0, 500.0)]);
    assert!(scene.did().is_empty() && outcome.done.len() == 1 && outcome.closer.is_none(), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The list is in a window beside the one in front, where the same word stands in a cell.
#[test]
fn a_click_after_a_scroll_is_for_what_was_scrolled_to() {
    let scene = Scene::new();
    let pc = scene.pc.clone();
    scene.finds(move |words, at, _| match (at, pc.world().did.is_empty()) {
        (None, _) => found(How::Name, words, (1780, 212)),
        (_, true) => nothing(),
        (_, false) => found(How::Name, words, (250, 430)),
    });
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 40)));
    let clicks = || Step { x: None, y: None, ..click("Örebro", 0.0, 0.0) };
    let outcome = scene.does(vec![scroll_to("Örebro", None), clicks()]);
    assert_eq!(scene.did(), ["go to Örebro", "click 250,430"], "{}", outcome.for_ai());
    // With Allow everything off, clicks are looked up before anything is done, so this one waits.
    scene.pc.world().did.clear();
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 60)));
    let careful = AppConfig { allow_all: false, review: ReviewMode::Never, ..scene.cfg.clone() };
    let outcome = scene.desk.carry_out(&careful, &scene.group(vec![scroll_to("Örebro", None), clicks()])).unwrap();
    assert_eq!(scene.did(), ["go to Örebro"], "{}", outcome.for_ai());
    // Any other click without a place is for the app in front, also when something comes between.
    scene.pc.world().did.clear();
    scene.pc.world().further_down.insert("Örebro".into(), Box::new(|w| w.paint(0, [30, 130, 340, 240], 80)));
    let outcome = scene.does(vec![scroll_to("Örebro", None), press("tab"), clicks()]);
    assert_eq!(scene.did(), ["go to Örebro", "press tab in 100", "click 1780,212"], "{}", outcome.for_ai());
}

/// “Klicka på Redigera för kund 1250”. Every row has that button, and the name tells which one.
#[test]
fn a_button_on_the_row_that_was_scrolled_to_is_clicked() {
    let scene = Scene::new();
    let pc = scene.pc.clone();
    scene.finds(move |words, at, _| {
        let world = pc.world();
        match (words, world.did.is_empty()) {
            ("Kund 1250", false) => found(How::Name, words, (250, 700)),
            ("Redigera", false) if at.is_none() && world.beside == "Kund 1250" => found(How::Name, words, (1100, 700)),
            _ => nothing(),
        }
    });
    scene.pc.world().further_down.insert("Kund 1250".into(), Box::new(|w| w.paint(0, [30, 130, 1900, 900], 40)));
    let edits = Step { beside: Some("Kund 1250".into()), x: None, y: None, ..click("Redigera", 0.0, 0.0) };
    let outcome = scene.does(vec![scroll_to("Kund 1250", None), edits]);
    assert_eq!(scene.did(), ["go to Kund 1250", "click 1100,700"], "{}", outcome.for_ai());
}

/// Looking for the words takes a while. Whatever the person does meanwhile comes first.
#[test]
fn nothing_scrolls_while_the_person_is_at_it() {
    let looks_for_long = |scene: &Scene, meanwhile: fn(&Desk)| {
        let (desk, mut first) = (scene.desk.clone(), true);
        scene.finds(move |_, at, _| {
            if std::mem::take(&mut first) {
                meanwhile(&desk);
            }
            std::thread::sleep(Duration::from_millis(100));
            at.map_or_else(nothing, |at| another_row("Skövde", at))
        });
    };
    let both = || [scroll_to("Örebro", None), click("Örebro", 101.0, 208.0)];
    for step in both() {
        // They click in another app, or say “stopp”.
        let scene = Scene::new();
        looks_for_long(&scene, |desk| desk.pc.world().person_presses());
        scene.pc.world().further_down.insert("Örebro".into(), Box::new(|_| {}));
        let outcome = scene.does(vec![step.clone()]);
        assert!(scene.did().is_empty() && outcome.for_ai().contains("used the mouse or the keyboard themselves"), "{:?} {}", scene.did(), outcome.for_ai());

        for knows in [true, false] {
            let scene = Scene::new();
            looks_for_long(&scene, |desk| desk.cancel.store(true, Ordering::SeqCst));
            if knows {
                scene.pc.world().further_down.insert("Örebro".into(), Box::new(|_| {}));
            }
            let ended = scene.desk.carry_out(&scene.cfg, &scene.group(vec![step.clone()]));
            assert!(matches!(ended, Err(Ended::Stopped)) && scene.did().is_empty(), "{:?}", scene.did());
            assert_eq!(scene.pc.cursor_pixels(), Ok((5, 5)), "the pointer stays where it is");
        }
    }
    // They move the mouse, or talk. With Allow everything off, all steps are looked up first.
    let moves = |desk: &Desk| (0..800).step_by(40).for_each(|ms| desk.pc.world().after(ms, move |w| w.pointer = (900 + ms as i32, 700)));
    let talks = |desk: &Desk| {
        let person = desk.person.clone();
        person.voice.google_hears(Instant::now());
        desk.pc.world().after(800, move |_| person.voice.google_heard(Instant::now()));
    };
    for (what, meanwhile) in [("moves the mouse", moves as fn(&Desk)), ("talks", talks)] {
        for mut scene in [Scene::new(), Scene::careful()] {
            scene.cfg.review = ReviewMode::Never;
            looks_for_long(&scene, meanwhile);
            scene.pc.world().further_down.insert("Örebro".into(), Box::new(|_| {}));
            let (when, began) = (Arc::new(Mutex::new(None)), Instant::now());
            let then = when.clone();
            scene.leads_to(move |_, _| *then.lock().unwrap() = Some(began.elapsed()));
            scene.does(vec![click("Örebro", 101.0, 208.0)]);
            let when = when.lock().unwrap().unwrap_or_default();
            assert!(scene.did() == ["show Örebro"] && when > Duration::from_millis(800), "someone {what}: {:?} after {when:?}", scene.did());
        }
    }
}

/// They click in another app just as the wheel turns.
#[test]
fn a_click_as_the_wheel_turns_ends_the_scrolling() {
    let scene = Scene::new();
    long_list(&scene, |_| false);
    let mut n = 0;
    scene.leads_to(move |w, _| {
        n += 1;
        w.paint(0, [30, 130, 340, 240], 40 + 20 * n);
        if n == 2 {
            w.person_presses();
        }
    });
    let outcome = scene.does(vec![scroll_to("Örebro", None), click("Örebro", 100.0, 200.0)]);
    assert!(scene.did().len() == 2 && outcome.for_ai().contains("used the mouse or the keyboard themselves"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// A dog barks once a second, and Google knows that it's no voice.
#[test]
fn a_dog_that_barks_doesnt_stop_the_scrolling() {
    let scene = Scene::new();
    let place = that_scrolls(&scene, 0, 9);
    long_list(&scene, move |_| place.load(Ordering::SeqCst) == 6);
    let group = scene.group(vec![scroll_to("Örebro", None)]);
    let (person, over) = (scene.desk.person.clone(), Arc::new(AtomicBool::new(false)));
    let ends = over.clone();
    let began = Instant::now();
    person.voice.begins(began);
    let barks = std::thread::spawn(move || {
        while !ends.load(Ordering::SeqCst) && began.elapsed() < Duration::from_secs(12) {
            std::thread::sleep(Duration::from_millis(550));
            person.voice.ends(Instant::now());
            std::thread::sleep(Duration::from_millis(450));
            person.voice.begins(Instant::now());
        }
    });
    let outcome = scene.carries_out(group);
    let took = began.elapsed();
    over.store(true, Ordering::SeqCst);
    barks.join().unwrap();
    assert!(took < Duration::from_secs(8) && outcome.for_ai().starts_with("Scrolled to “Örebro”"), "{took:?} {}", outcome.for_ai());
}

// ------------------------------------------------------------ what came of it

#[test]
fn the_ai_hears_what_really_changed() {
    // The box that is ticked is 11 pixels wide.
    let scene = Scene::new();
    scene.leads_to(|w, _| w.paint(0, [1284, 715, 11, 11], 30));
    let outcome = scene.does(vec![click("Kom ihåg mig", 500.0, 500.0)]);
    assert_eq!(outcome.effect, Some(Effect::OnlyThere));

    let scene = Scene::new();
    let outcome = scene.does(vec![click("Spara", 500.0, 500.0)]);
    assert!(outcome.for_ai().contains("Nothing on the screen changed"), "{}", outcome.for_ai());

    // A short word is too little to notice, so nothing is said about it.
    let outcome = Scene::new().does(vec![write("42")]);
    assert_eq!(outcome.for_ai(), "Typed 2 characters.");

    // A menu that has come up stands still, and nobody has to wait for it.
    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(150, |w| w.paint(0, [900, 400, 300, 500], 30)));
    let outcome = scene.does(vec![click("Arkiv", 500.0, 500.0)]);
    assert_eq!(outcome.effect, Some(Effect::Something));
    assert!(!outcome.still_moves && !outcome.for_ai().contains("still moving"), "{}", outcome.for_ai());
}

/// A box to tick or a switch, which changes when it's clicked. The box is 11 pixels wide.
struct Switch {
    name: &'static str,
    at: (i32, i32),
    on: bool,
}

fn with_switches(scene: &Scene, switches: [Switch; 2]) {
    let switches = Arc::new(Mutex::new(switches));
    let clicked = switches.clone();
    scene.leads_to(move |w, did| for Switch { at: (x, y), on, .. } in clicked.lock().unwrap().iter_mut() {
        if did == format!("click {x},{y}") {
            *on = !*on;
            w.paint(0, [*x as usize + 4, *y as usize - 5, 11, 11], if *on { 30 } else { 235 });
        }
    });
    scene.finds(move |words, at, _| {
        let switches = switches.lock().unwrap();
        let it = switches.iter().find(|it| it.name == words || (words.is_empty() && Some(it.at) == at));
        it.map_or_else(nothing, |it| that_is(it.on, found(How::Name, it.name, it.at)))
    });
}

/// “Stäng av Bluetooth.” An AI sees a small switch poorly, and may turn on what was off already.
#[test]
fn the_ai_hears_whether_a_switch_is_on() {
    let scene = Scene::new();
    with_switches(&scene, [Switch { name: "Bluetooth", at: (1280, 720), on: false }, Switch { name: "Wi-Fi", at: (1280, 864), on: true }]);
    let outcome = scene.does(vec![click("Bluetooth", 500.0, 500.0), click("Wi-Fi", 500.0, 600.0)]);
    let heard = outcome.for_ai();
    assert!(heard.starts_with("Clicked “Bluetooth”. “Bluetooth” is on now. Clicked “Wi-Fi”. “Wi-Fi” is off now. Only what was clicked"), "{heard}");
    assert_eq!(outcome.on, Some(false));
    let heard = scene.does(vec![click("Wi-Fi", 500.0, 600.0), wait_for(None, 1), click("Bluetooth", 500.0, 500.0)]).for_ai();
    assert!(heard.starts_with("Clicked “Wi-Fi”. “Wi-Fi” is on now. Waited") && heard.contains("“Bluetooth” is off now"), "{heard}");
    // Too little of it shows to be noticed, but it did change.
    let scene = Scene::new();
    let on = Arc::new(AtomicBool::new(false));
    let turns = on.clone();
    scene.leads_to(move |_, _| {
        turns.fetch_xor(true, Ordering::SeqCst);
    });
    scene.finds(move |words, at, _| that_is(on.load(Ordering::SeqCst), found(How::Name, words, at.unwrap())));
    let heard = scene.does(vec![click("Ljud", 500.0, 500.0)]).for_ai();
    assert!(heard.starts_with("Clicked “Ljud”. “Ljud” is on now") && !heard.contains("Nothing on the screen changed"), "{heard}");
}

/// The page has much to do, so it tells a while after it has shown it. “Stäng av wifi och slå på det igen.”
#[test]
fn an_app_may_be_late_to_tell_that_a_switch_is_on() {
    for (late, again) in [(250, false), (600, false), (400, true), (600, true)] {
        let scene = Scene::new();
        let told = Arc::new(Mutex::new([true, true]));
        let tells = told.clone();
        scene.leads_to(move |w, did| {
            let n = usize::from(did == "click 1280,864");
            let (tells, shade) = (tells.clone(), if w.did.len() % 2 == 1 { 30 } else { 200 });
            w.paint(0, [1256, 708 + 144 * n, 48, 24], shade);
            w.after(late, move |_| tells.lock().unwrap()[n] ^= true);
        });
        scene.finds(move |words, at, _| that_is(told.lock().unwrap()[usize::from(at.unwrap().1 > 800)], found(How::Name, words, at.unwrap())));
        let (second, y) = if again { ("Bluetooth", 500.0) } else { ("Wi-Fi", 600.0) };
        let heard = scene.does(vec![click("Bluetooth", 500.0, 500.0), click(second, 500.0, y)]).for_ai();
        let last = if again { "“Bluetooth” is on now" } else { "“Wi-Fi” is off now" };
        assert!(heard.starts_with(&format!("Clicked “Bluetooth”. “Bluetooth” is off now. Clicked “{second}”. {last}")), "{late} ms late: {heard}");
    }
}

/// The click led to nothing, or something else is there now.
#[test]
fn nobody_guesses_whether_a_switch_is_on() {
    let scene = Scene::new();
    scene.finds(|words, at, _| that_is(true, found(How::Name, words, at.unwrap())));
    let outcome = scene.does(vec![click("Ljud", 500.0, 500.0)]);
    assert!(outcome.on.is_none() && outcome.for_ai().starts_with("Clicked “Ljud”. Nothing on the screen changed"), "{}", outcome.for_ai());
    // What is there afterwards: one further down, or the same one. That may have got wider, and tell its own
    // name when the AI only knew the one of its row.
    for (name, down, wide, tells) in [("Ljud", 24, 80, false), ("Ljud", 0, 92, true), ("", 0, 80, true), ("Markera raden", 0, 80, true)] {
        let scene = Scene::new();
        let mut before = true;
        scene.finds(move |words, at, _| {
            let first = std::mem::take(&mut before);
            let mut answer = that_is(first, found(How::Name, if first { words } else { name }, at.unwrap()));
            answer.found.iter_mut().filter(|_| !first).for_each(|it| (it.top, it.width) = (it.top + down, wide));
            answer
        });
        scene.leads_to(|w, _| w.paint(0, [200, 200, 1500, 900], 60));
        let outcome = scene.does(vec![click("Ljud", 500.0, 500.0)]);
        assert_eq!(outcome.on, tells.then_some(false), "“{name}”, {down} px down, {wide} px wide: {}", outcome.for_ai());
        assert_eq!(outcome.for_ai().contains("“Ljud” is off now"), tells);
    }
}

/// In Windows' own Settings, the row is called “Aviseringar” and the switch in it has no name. The helper gives all of
/// the row, and tells whether the switch in it is on. Asked about the place, it gives only the switch.
#[test]
fn a_switch_in_a_row_with_a_name_is_told_about() {
    let scene = Scene::new();
    let on = Arc::new(AtomicBool::new(false));
    let turns = on.clone();
    scene.finds(move |words, at, _| {
        let mut it = that_is(on.load(Ordering::SeqCst), found(How::Name, words, at.unwrap()));
        let place = if words.is_empty() { (1255, 705, 50, 30) } else { (625, 690, 700, 60) };
        it.found.iter_mut().for_each(|it| (it.left, it.top, it.width, it.height) = place);
        it
    });
    scene.leads_to(move |w, _| {
        turns.fetch_xor(true, Ordering::SeqCst);
        w.paint(0, [1255, 705, 50, 30], 30);
    });
    let heard = scene.does(vec![click("Aviseringar", 500.0, 500.0)]).for_ai();
    assert!(heard.contains("“Aviseringar” is on now"), "{heard}");
}

/// “Slå på Bluetooth och öppna Spotify.” It was on already, so the click turned it off. That shows after 0.3 seconds, and by
/// then another app would be in front.
#[test]
fn a_switch_is_looked_at_before_another_app_comes_forward() {
    let scene = Scene::new();
    let on = Arc::new(AtomicBool::new(true));
    let turns = on.clone();
    let pc = scene.pc.clone();
    scene.finds(move |words, at, _| if pc.active_window() == 100 { that_is(on.load(Ordering::SeqCst), found(How::Name, words, at.unwrap())) } else { nothing() });
    scene.pc.world().apps.insert("spotify".into(), (Duration::from_millis(200), window(300, "spotify.exe", 0)));
    scene.leads_to(move |w, did| if did.starts_with("click") {
        let turns = turns.clone();
        w.after(200, move |w| {
            w.paint(0, [1256, 708, 48, 24], 30);
            turns.store(false, Ordering::SeqCst);
        });
    });
    let heard = scene.does(vec![click("Bluetooth", 500.0, 500.0), Step { action: "open".into(), text: Some("spotify".into()), ..Default::default() }]).for_ai();
    assert!(heard.contains("“Bluetooth” is off now") && heard.contains("Opened"), "{heard}");
}

/// “Stäng av realtidsskyddet.” It's off when the person has said yes to Windows.
#[test]
fn a_switch_that_windows_asks_about_is_told_about() {
    let scene = Scene::new();
    let on = Arc::new(AtomicBool::new(true));
    let turns = on.clone();
    scene.finds(move |words, at, _| that_is(on.load(Ordering::SeqCst), found(How::Name, words, at.unwrap())));
    scene.leads_to(move |w, _| {
        let turns = turns.clone();
        w.after(300, |w| w.asks_permission = true);
        w.after(2000, |w| w.asks_permission = false);
        w.after(2400, move |w| {
            w.paint(0, [1256, 708, 48, 24], 30);
            turns.store(false, Ordering::SeqCst);
        });
    });
    let heard = scene.does(vec![click("Realtidsskydd", 500.0, 500.0)]).for_ai();
    assert!(heard.contains("“Realtidsskydd” is off now"), "{heard}");
}

/// An installer takes a while to come up after the yes. An AI that hears that nothing changed starts it once more.
#[test]
fn nobody_says_that_a_yes_led_to_nothing() {
    let scene = Scene::new();
    scene.leads_to(|w, _| {
        w.after(200, |w| w.asks_permission = true);
        w.after(1000, |w| w.asks_permission = false);
    });
    let outcome = scene.does(vec![Step { action: "double_click".into(), ..click("setup.exe", 500.0, 500.0) }]);
    assert!(outcome.effect.is_none() && !outcome.for_ai().contains("Nothing on the screen"), "{:?} {}", outcome.effect, outcome.for_ai());
}

#[test]
fn a_question_from_windows_is_waited_for_and_told() {
    let scene = Scene::new();
    scene.leads_to(|w, _| {
        w.asks_permission = true;
        w.after(700, |w| {
            w.asks_permission = false;
            w.bring(window(300, "setup.exe", 0));
        });
    });
    let began = Instant::now();
    let outcome = scene.does(vec![click("Installera", 500.0, 500.0)]);
    assert!(began.elapsed() >= Duration::from_millis(700));
    assert!(outcome.for_ai().contains("asked the person for permission"), "{}", outcome.for_ai());
    assert!(scene.bar_says("asking you for permission"));
}

/// The place where the button is that these scenes are about, and how wide it is.
fn a_button(wide: i32, at: (i32, i32)) -> Answer {
    let mut answer = found(How::Name, "Exportera", at);
    answer.found.iter_mut().for_each(|it| (it.left, it.top, it.width, it.height) = (1280 - wide / 2, 700, wide, 40));
    answer
}

/// A button lights up as soon as it's clicked, and what it leads to takes longer. The AI has to see
/// that, and not only the button.
#[test]
fn the_picture_waits_for_what_a_button_leads_to() {
    for (wide, after) in [(100, 600), (900, 600), (100, 850)] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some(("list", false));
        scene.finds(move |_, at, _| a_button(wide, at.unwrap()));
        scene.leads_to(move |w, _| {
            w.paint(0, [1280 - wide as usize / 2, 700, wide as usize, 40], 180);
            w.after(after, |w| w.paint(0, [600, 200, 900, 400], 30));
        });
        let outcome = scene.does(vec![click("Exportera", 500.0, 500.0)]);
        assert_eq!(outcome.effect, Some(Effect::Something), "{wide} px, after {after} ms: {}", outcome.for_ai());
        // An app with much to do isn't asked over and over.
        assert_eq!(scene.pc.world().asked_for_focus, 1);
    }
    // A card is large, and what comes up in it is just what the click led to.
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    scene.finds(|_, at, _| {
        let mut card = a_button(900, at.unwrap());
        card.found.iter_mut().for_each(|it| (it.top, it.height) = (400, 600));
        card
    });
    scene.leads_to(|w, _| w.paint(0, [900, 420, 700, 200], 60));
    assert_eq!(scene.does(vec![click("Exportera", 500.0, 500.0)]).effect, Some(Effect::Something));
    // Only the button is different, also when it's wide.
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    scene.finds(|_, at, _| a_button(900, at.unwrap()));
    scene.leads_to(|w, _| w.paint(0, [830, 700, 900, 40], 180));
    assert_eq!(scene.does(vec![click("Exportera", 500.0, 500.0)]).effect, Some(Effect::OnlyThere));
}

/// Something else than what was clicked often changes in the same moment, too: another row loses its color, the
/// box that was written in loses the line around it, or the menu goes away. What the click leads to comes later.
/// A button may also lie over the document that has the keyboard.
#[test]
fn little_beside_what_was_clicked_isnt_what_it_led_to() {
    for (what, clicked, other, field) in [
        ("only the button lights up", [1230, 700, 100, 40], None, ("list", false)),
        ("another row was chosen before", [100, 420, 500, 60], Some(([100, 300, 500, 60], 235)), ("list", false)),
        ("a box had a line around it", [1230, 700, 100, 40], Some(([1000, 500, 500, 44], 200)), ("list", false)),
        ("it was in a menu", [104, 200, 712, 40], Some(([100, 60, 720, 900], 235)), ("list", false)),
        ("it lies over the document", [1230, 700, 100, 40], None, ("text", true)),
    ] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some(field);
        if let Some((place, _)) = other {
            scene.pc.world().paint(0, place, 110);
        }
        scene.finds(move |name, _, _| {
            let [left, top, width, height] = clicked;
            let mut it = found(How::Name, name, (left + width / 2, top + height / 2));
            it.found.iter_mut().for_each(|it| (it.left, it.top, it.width, it.height, it.menu) = (left, top, width, height, what == "it was in a menu"));
            it
        });
        let up = Arc::new(AtomicBool::new(false));
        let there = up.clone();
        scene.leads_to(move |w, _| {
            if let Some((place, then)) = other {
                w.paint(0, place, then);
            }
            w.paint(0, clicked.map(|n| n as usize), 180);
            let up = up.clone();
            w.after(600, move |w| {
                w.paint(0, [700, 200, 1700, 1000], 60);
                up.store(true, Ordering::SeqCst);
            });
        });
        let heard = scene.does(vec![click("Faktura 1451", 500.0, 500.0)]).for_ai();
        assert!(there.load(Ordering::SeqCst), "{what}, and the picture went before anything had come up: {heard}");
    }
    // Only the last step was in a menu, or not.
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    scene.finds(|name, at, _| {
        let mut it = found(How::Name, name, at.unwrap());
        it.found.iter_mut().for_each(|it| it.menu = true);
        it
    });
    let (began, pressed) = (Instant::now(), Arc::new(Mutex::new(None)));
    let notes = pressed.clone();
    scene.leads_to(move |w, did| if did.starts_with("press") {
        *notes.lock().unwrap() = Some(began.elapsed());
        w.paint(0, [200, 200, 1500, 900], 60);
    });
    scene.does(vec![click("Sök", 500.0, 500.0), press("enter")]);
    let took = began.elapsed() - pressed.lock().unwrap().unwrap();
    assert!(took < Duration::from_millis(800), "{took:?}");
    // Keys that lead to something are waited for in the same way, but not a letter in bold.
    for (keys, waits) in [("enter", true), ("ctrl+s", true), ("ctrl+b", false)] {
        let scene = Scene::new();
        scene.leads_to(|w, _| {
            w.paint(0, [100, 20, 300, 24], 110);
            w.after(600, |w| w.paint(0, [700, 200, 1700, 1000], 60));
        });
        let began = Instant::now();
        scene.does(vec![press(keys)]);
        assert_eq!(began.elapsed() > Duration::from_millis(600), waits, "{keys}: {:?}", began.elapsed());
    }
}

/// The person says yes to Windows, and the window of what starts then comes up 0.7 seconds after that. The time
/// that they need isn't a part of the wait.
#[test]
fn what_a_yes_to_windows_leads_to_is_waited_for() {
    for (steps, answers, comes) in [(vec![], 1500, 700), (vec![wait_for(None, 3)], 4300, 1000)] {
        let scene = Scene::new();
        let up = Arc::new(AtomicBool::new(false));
        let there = up.clone();
        scene.leads_to(move |w, _| {
            let up = up.clone();
            w.after(300, |w| w.asks_permission = true);
            w.after(answers, |w| w.asks_permission = false);
            w.after(answers + comes, move |w| {
                w.bring(window(300, "setup.exe", 0));
                w.paint(0, [600, 200, 900, 600], 30);
                up.store(true, Ordering::SeqCst);
            });
        });
        let heard = scene.does([vec![click("Installera", 500.0, 500.0)], steps].concat()).for_ai();
        assert!(there.load(Ordering::SeqCst), "it isn't up yet: {heard}");
    }
}

/// “Logga in” turns pale and shows that it's working. That isn't all that the click leads to.
#[test]
fn the_ai_hears_that_a_button_is_still_at_it() {
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    scene.finds(|_, at, _| a_button(400, at.unwrap()));
    scene.leads_to(|w, _| {
        w.paint(0, [1080, 700, 400, 40], 180);
        w.film = Some((0, [1264, 704, 32, 32]));
    });
    let heard = scene.does(vec![click("Logga in", 500.0, 500.0)]).for_ai();
    assert!(heard.contains("Only what was clicked looks different now, and it’s still moving. If it’s loading, wait"), "{heard}");
}

/// A switch and a box to write in have nothing more to show than themselves.
#[test]
fn nobody_waits_for_more_than_a_switch_or_a_field_shows() {
    let took = |scene: &Scene| {
        let began = Instant::now();
        let outcome = scene.does(vec![click("Exportera", 500.0, 500.0)]);
        (began.elapsed(), outcome.effect)
    };
    let lights_up = |scene: &Scene| scene.leads_to(|w, _| w.paint(0, [1230, 700, 100, 40], 180));
    // The keyboard is in it then.
    let scene = Scene::new();
    scene.pc.world().field_at = Some([1230, 700, 100, 40]);
    lights_up(&scene);
    let (field, effect) = took(&scene);
    assert_eq!(effect, Some(Effect::OnlyThere));
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    let pc = scene.pc.clone();
    scene.finds(move |_, at, _| that_is(pc.world().did.is_empty(), a_button(100, at.unwrap())));
    lights_up(&scene);
    let (switch, _) = took(&scene);
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    lights_up(&scene);
    let (button, _) = took(&scene);
    // And when something has come up, that was it.
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    scene.leads_to(|w, _| {
        w.paint(0, [1230, 700, 100, 40], 180);
        w.paint(0, [1230, 760, 400, 500], 60);
    });
    let (menu, effect) = took(&scene);
    assert_eq!(effect, Some(Effect::Something));
    // A small one, when the app tells that the keyboard is in it now.
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("menu", false));
    scene.leads_to(|w, _| w.paint(0, [1230, 760, 200, 200], 60));
    let (small, _) = took(&scene);
    let less = Duration::from_millis(350);
    assert!([field, switch, menu, small].iter().all(|took| *took + less < button), "a field {field:?}, a switch {switch:?}, menus {menu:?} and {small:?}, a button {button:?}");
}

fn wait_for(words: Option<&str>, seconds: i64) -> Step {
    Step { action: "wait".into(), target: words.map(str::to_string), seconds: Some(seconds as _), effect: Some("none".into()), ..Default::default() }
}

#[test]
fn a_wait_is_over_when_the_words_stand_in_several_places() {
    let scene = Scene::new();
    let since = Instant::now();
    scene.finds(move |_, _, _| if since.elapsed() < Duration::from_millis(600) { nothing() } else { several(3) });
    let outcome = scene.does(vec![wait_for(Some("Nyheter"), 5)]);
    assert!(outcome.for_ai().contains("“Nyheter” is there now"), "{}", outcome.for_ai());
    // The words are the AI's own, so the bar doesn't say them.
    assert!(scene.bar.lock().unwrap().iter().all(|said| !said.contains("Nyheter")));
}

/// “Säg till när den är klar.” The words stood there already from the time before, or in the middle of a
/// text that says something else.
#[test]
fn words_that_were_there_from_the_start_arent_what_was_waited_for() {
    let scene = Scene::new();
    scene.finds(|words, _, _| found(How::Name, words, (700, 480)));
    let heard = scene.does(vec![wait_for(Some("Klar"), 5)]).for_ai();
    assert!(heard.contains("“Klar” was there at once") && !heard.contains("is there now"), "{heard}");
    // “Klar om 3 minuter”, and then “Klar”.
    let scene = Scene::new();
    let since = Instant::now();
    let after = move |ms: u64| since.elapsed() >= Duration::from_millis(ms);
    scene.finds(move |words, _, _| if after(1500) { found(How::Name, words, (700, 480)) } else { found(How::Like, "Klar om 3 minuter", (700, 480)) });
    let heard = scene.does(vec![wait_for(Some("Klar"), 5)]).for_ai();
    assert!(after(1500) && heard.contains("“Klar” is there now"), "{heard}");
    let scene = Scene::new();
    scene.finds(|_, _, _| found(How::Like, "Klar om 3 minuter", (700, 480)));
    let heard = scene.does(vec![wait_for(Some("Klar"), 1)]).for_ai();
    assert!(heard.contains("Waited 1 s") && heard.contains("only in a longer text"), "{heard}");
    // “Filen är nedladdad” has come up, and that says it.
    let scene = Scene::new();
    let since = Instant::now();
    scene.finds(move |_, _, _| if since.elapsed() < Duration::from_millis(600) { nothing() } else { found(How::Like, "Filen är nedladdad", (700, 480)) });
    let heard = scene.does(vec![wait_for(Some("nedladdad"), 5)]).for_ai();
    assert!(since.elapsed() < Duration::from_secs(4) && heard.contains("“nedladdad” is in a longer text now, so read it"), "{heard}");
    // The app has too much to do to tell at first, so nobody knows whether it has come up.
    let scene = Scene::new();
    let mut looks = 0;
    scene.finds(move |words, _, _| {
        looks += 1;
        if looks < 3 { Answer { too_slow: true, ..Default::default() } } else { found(How::Name, words, (700, 480)) }
    });
    let heard = scene.does(vec![wait_for(Some("Klar"), 5)]).for_ai();
    assert!(!heard.contains("is there now"), "{heard}");
    let scene = Scene::new();
    scene.finds(|_, _, _| Answer { too_slow: true, ..Default::default() });
    let heard = scene.does(vec![wait_for(Some("Klar"), 1)]).for_ai();
    assert!(heard.contains("too busy to tell whether “Klar” is there"), "{heard}");
}

/// “Exportera, och säg till när det är klart.” A quick app says “Exporten är klar” at once, or has said it while the
/// AI was thinking. Or “Klar om 3 minuter” stands there, and another text comes up. It may also be the button itself
/// that says “Sparat”, and nobody can click that.
#[test]
fn what_has_come_up_is_what_was_waited_for() {
    let (countdown, done) = ((700, 480), (1500, 900));
    let in_a_text = |places: &[(i32, i32)]| Answer { several: 2, in_a_text: places.to_vec(), ..Default::default() };
    for (steps, comes_after, in_grey) in [
        (vec![click("Exportera", 500.0, 500.0), wait_for(Some("klar"), 6)], 0, false),
        (vec![click("Spara", 500.0, 500.0), wait_for(Some("Sparat"), 6)], 0, true),
        (vec![wait_for(Some("klar"), 6)], 0, false),
        (vec![wait_for(Some("klar"), 6)], 1200, false),
        (vec![wait_for(Some("Sparat"), 6)], 1200, true),
    ] {
        let scene = Scene::new();
        let group = scene.group(steps.clone());
        let is_done = Arc::new(AtomicBool::new(false));
        let gets_done = is_done.clone();
        let come = move |w: &mut World| {
            gets_done.store(true, Ordering::SeqCst);
            w.paint(0, [1300, 880, 400, 40], 60);
        };
        if steps.len() == 1 && comes_after == 0 {
            come(&mut scene.pc.world());
        } else if steps.len() == 1 {
            scene.pc.world().after(comes_after, come);
        } else {
            let mut come = Some(come);
            scene.leads_to(move |w, _| if let Some(come) = come.take() { come(w) });
        }
        scene.finds(move |words, at, _| match (at, is_done.load(Ordering::SeqCst)) {
            (Some(at), _) => found(How::Name, words, at),
            (_, true) if in_grey => crate::made_up::in_grey(found(How::Name, words, done)),
            (_, true) => in_a_text(&[countdown, done]),
            (_, false) if in_grey => nothing(),
            (_, false) => in_a_text(&[countdown]),
        });
        let began = Instant::now();
        let heard = scene.carries_out(group).for_ai();
        let took = began.elapsed();
        let says = if in_grey { "is there now, but it’s greyed out" } else { "is in a longer text now" };
        assert!(took < Duration::from_secs(4) && heard.contains(says), "{steps:?}: {took:?} {heard}");
    }
}

/// “Skicka” is grey for as long as a file is on its way, and a bar fills up right above it. Or “Klar om 3 minuter” has one
/// right below, or an older “Klar” on the row above. All of that was there when the AI looked, so none of it is new.
#[test]
fn a_bar_beside_the_words_doesnt_make_them_new() {
    // The made-up PC only gives small pictures, so it isn't as near here as it may be.
    for (words, bar) in [("Skicka", [560, 376, 280, 40]), ("Klar om", [560, 544, 280, 40]), ("Klar", [560, 544, 280, 40])] {
        let scene = Scene::new();
        scene.pc.world().paint(0, bar, 60);
        scene.finds(move |words, _, _| match words {
            "Skicka" => in_grey(found(How::Name, words, (700, 480))),
            "Klar" => found(How::Name, words, (700, 480)),
            _ => found(How::Like, "Klar om 3 minuter", (700, 480)),
        });
        let group = scene.group(vec![wait_for(Some(words), 1)]);
        scene.pc.world().paint(0, bar, 180);
        let heard = scene.carries_out(group).for_ai();
        assert!(!heard.contains(" now"), "{heard}");
    }
}

/// The AI has heard that “Skicka” is grey. It waits for that and clicks, in one call, while a bar fills up right above it.
#[test]
fn a_grey_button_right_beside_a_bar_is_waited_for() {
    let scene = Scene::new();
    let since = Instant::now();
    let is_awake = move || since.elapsed() > Duration::from_millis(2500);
    scene.finds(move |words, at, _| {
        let it = found(How::Name, words, at.unwrap_or((1280, 720)));
        if is_awake() { it } else { in_grey(it) }
    });
    let bar = [1140, 664, 280, 32];
    scene.pc.world().paint(0, bar, 60);
    let first = scene.does(vec![click("Skicka", 500.0, 500.0)]);
    let group = scene.group(vec![wait_for(Some("Skicka"), 8), click("Skicka", 500.0, 500.0)]);
    scene.pc.world().paint(0, bar, 180);
    let heard = scene.carries_out(Group { held_back: first.held_back.into_iter().collect(), ..group }).for_ai();
    assert!(is_awake() && scene.did() == ["click 1280,720"], "{:?} after {:?}: {heard}", scene.did(), since.elapsed());
}

/// “Nästa” is both above and below the questions. The AI has heard that one of them is grey, and waits for that one.
#[test]
fn the_button_that_was_grey_is_the_one_that_is_waited_for() {
    let scene = Scene::new();
    let since = Instant::now();
    let is_awake = move || since.elapsed() > Duration::from_millis(2500);
    scene.finds(move |words, at, _| match at {
        Some(at) if is_awake() => found(How::Name, words, at),
        Some(at) => in_grey(found(How::Name, words, at)),
        None => several(2),
    });
    let first = scene.does(vec![click("Nästa", 500.0, 500.0)]);
    let group = scene.group(vec![wait_for(Some("Nästa"), 8), click("Nästa", 500.0, 500.0)]);
    let heard = scene.carries_out(Group { held_back: first.held_back.into_iter().collect(), ..group }).for_ai();
    assert!(is_awake() && scene.did() == ["click 1280,720"], "{:?} after {:?}: {heard}", scene.did(), since.elapsed());
}

/// The AI has heard that “Skicka” is grey, and fills in what was missing. That wakes the button at once, before Glide begins
/// to wait for it.
#[test]
fn a_button_that_woke_before_the_wait_is_new() {
    let scene = Scene::new();
    let awake = Arc::new(AtomicBool::new(false));
    let wakes = awake.clone();
    scene.finds(move |words, at, _| {
        let it = found(How::Name, words, at.unwrap_or((1280, 720)));
        if words == "Skicka" && !awake.load(Ordering::SeqCst) { in_grey(it) } else { it }
    });
    scene.leads_to(move |_, did| if did.starts_with("type") { wakes.store(true, Ordering::SeqCst) });
    let first = scene.does(vec![click("Skicka", 500.0, 500.0)]);
    let group = scene.group(vec![write("Anna"), wait_for(Some("Skicka"), 5), send(click("Skicka", 500.0, 500.0))]);
    let heard = scene.carries_out(Group { held_back: first.held_back.into_iter().collect(), ..group }).for_ai();
    assert!(scene.did() == ["type Anna", "click 1280,720"] && heard.contains("“Skicka” is there now"), "{:?} {heard}", scene.did());
}

/// “Vänta tills filen är uppladdad och skicka.” It never gets there, and then nothing is sent without it.
#[test]
fn nothing_more_is_done_after_a_wait_in_vain() {
    let scene = Scene::new();
    scene.finds(|words, at, _| at.map_or_else(nothing, |at| found(How::Name, words, at)));
    let heard = scene.does(vec![wait_for(Some("Uppladdad"), 1), send(click("Skicka", 500.0, 500.0))]).for_ai();
    assert!(scene.did().is_empty() && heard.contains("hasn’t come up") && heard.contains("1 step(s) weren’t done"), "{:?} {heard}", scene.did());
    // Without words it's only a pause.
    let scene = Scene::new();
    scene.does(vec![wait_for(None, 1), click("Skicka", 500.0, 500.0)]);
    assert_eq!(scene.did(), ["click 1280,720"]);
}

/// Something went round between the clicks. When what was waited for is there, nothing does.
#[test]
fn nothing_still_moves_when_what_was_waited_for_is_there() {
    let scene = Scene::new();
    scene.pc.world().film = Some((0, [1200, 600, 48, 48]));
    scene.pc.world().after(2500, |w| w.film = None);
    let since = Instant::now();
    scene.finds(move |words, at, _| match at {
        Some(at) => found(How::Name, words, at),
        None if since.elapsed() < Duration::from_millis(3500) => nothing(),
        None => found(How::Name, words, (700, 480)),
    });
    let heard = scene.does(vec![click("A", 500.0, 500.0), click("B", 300.0, 500.0), wait_for(Some("Klar"), 8)]).for_ai();
    assert!(heard.contains("“Klar” is there now") && !heard.contains("still moving"), "{heard}");
}

/// “Klicka på Nästa när det går.”
#[test]
fn a_wait_for_a_button_ends_when_it_can_be_clicked() {
    let scene = Scene::new();
    let since = Instant::now();
    let is_awake = move || since.elapsed() >= Duration::from_millis(1500);
    scene.finds(move |words, _, _| if is_awake() { found(How::Name, words, (700, 480)) } else { in_grey(found(How::Name, words, (700, 480))) });
    let heard = scene.does(vec![wait_for(Some("Nästa"), 5)]).for_ai();
    assert!(is_awake() && heard.contains("“Nästa” is there now"), "{heard}");
    let scene = Scene::new();
    scene.finds(|words, _, _| in_grey(found(How::Name, words, (700, 480))));
    let heard = scene.does(vec![wait_for(Some("Nästa"), 1)]).for_ai();
    assert!(heard.contains("Waited 1 s") && heard.contains("greyed out"), "{heard}");
}

/// Something goes round on the page until it's ready.
#[test]
fn a_wait_goes_on_for_as_long_as_only_a_spinner_moves() {
    let scene = Scene::new();
    scene.pc.world().film = Some((0, [1200, 600, 48, 48]));
    scene.pc.world().after(2500, |w| {
        w.film = None;
        w.paint(0, [300, 300, 1500, 700], 60);
    });
    let began = Instant::now();
    let heard = scene.does(vec![wait_for(None, 8)]).for_ai();
    let took = began.elapsed();
    assert!((2500..5000).contains(&took.as_millis()) && heard.contains("until something changed"), "{took:?}: {heard}");
    let scene = Scene::new();
    scene.pc.world().film = Some((0, [1200, 600, 48, 48]));
    let heard = scene.does(vec![wait_for(None, 2)]).for_ai();
    assert!(heard.contains("Waited 2 s. Nothing has come up but what is moving now") && !heard.contains("until something"), "{heard}");
    // “Spela upp den.” The film begins where its picture was, and that is all.
    let scene = Scene::new();
    scene.pc.world().paint(0, [600, 300, 1280, 720], 90);
    scene.leads_to(|w, _| w.film = Some((0, [600, 300, 1280, 720])));
    let heard = scene.does(vec![click("Spela", 500.0, 500.0), wait_for(None, 2)]).for_ai();
    assert!(heard.contains("a film that has begun"), "{heard}");
    // The page got ready while the AI was thinking, and only something in a corner goes on moving.
    for film in [None, Some((0, [100, 100, 240, 160]))] {
        let scene = Scene::new();
        scene.pc.world().film = film;
        let group = scene.group(vec![wait_for(None, 8)]);
        // There is something to read on it.
        for n in 0..90 {
            scene.pc.world().paint(0, [600 + 16 * n, 300, 16, 700], [40, 90, 60, 120, 75][n % 5]);
        }
        let began = Instant::now();
        let heard = scene.carries_out(group).for_ai();
        assert!(began.elapsed() < Duration::from_secs(3) && heard.contains("until something changed"), "{film:?}: {:?} {heard}", began.elapsed());
    }
    // The other screen is smaller, and everything on it is new.
    let other = Step { action: "switch_screen".into(), screen: Some(2), effect: Some("none".into()), ..Default::default() };
    let scene = Scene::new();
    scene.leads_to(|w, _| w.paint(0, [200, 200, 1500, 900], 60));
    let heard = scene.does(vec![write("Hej"), other, wait_for(None, 3)]).for_ai();
    assert!(heard.contains("until something changed"), "{heard}");
}

/// “Klicka på Exportera och vänta.” The button lights up at once, or says “Exporterar…”, and what it leads to comes
/// after 1.5 seconds. It may also be the button itself that says “Klart” by then. What someone writes shows at
/// once, too, and the suggestions come later. And so does another row that isn't chosen any more.
#[test]
fn a_wait_waits_for_more_than_the_step_before_it() {
    let button = [1230, 700, 100, 40];
    for (what, step, at_once, then, after) in [
        ("a dialog", click("Exportera", 500.0, 500.0), button, [600, 200, 900, 400], 1500),
        ("the button itself", click("Exportera", 500.0, 500.0), button, button, 1500),
        ("suggestions", write("Storgatan 1"), [912, 511, 90, 22], [900, 700, 700, 500], 1500),
        ("another mail", click("Exportera", 500.0, 500.0), [100, 300, 500, 60], [700, 200, 1700, 1000], 750),
    ] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some(("list", what == "suggestions"));
        scene.pc.world().field_at = Some([900, 500, 700, 44]);
        scene.finds(|_, at, _| a_button(100, at.unwrap()));
        let up = Arc::new(AtomicBool::new(false));
        let there = up.clone();
        let mut begun = false;
        scene.leads_to(move |w, _| if !std::mem::replace(&mut begun, true) {
            w.paint(0, at_once, 180);
            let up = up.clone();
            w.after(after, move |w| {
                w.paint(0, then, 30);
                up.store(true, Ordering::SeqCst);
            });
        });
        let began = Instant::now();
        let heard = scene.does(vec![step, wait_for(None, 8)]).for_ai();
        assert!(there.load(Ordering::SeqCst) && heard.contains("until something changed"), "{what}: {heard}");
        assert!(began.elapsed() < Duration::from_secs(5), "{what}: {:?}", began.elapsed());
    }
}

/// “Läs mer” opens the browser on the other screen while Glide waits, and what is in it comes a moment later. The AI has
/// never seen that window, so nothing more is done before it has.
#[test]
fn a_wait_that_ends_on_the_other_screen_shows_what_came_up_there() {
    let next = || click("Stäng", 900.0, 100.0);
    for (what, steps) in [
        ("a click before it", vec![click("Läs mer", 500.0, 500.0), wait_for(None, 8), next()]),
        ("only the wait", vec![wait_for(None, 8), next()]),
        ("keys", vec![click("Läs mer", 500.0, 500.0), wait_for(None, 8), press("ctrl+w")]),
    ] {
        for all in [false, true] {
            let scene = Scene::new();
            let up = Arc::new(AtomicBool::new(false));
            let there = up.clone();
            let steps: Vec<Step> = if all { steps.iter().map(|s| on(1, s.clone())).collect() } else { steps.clone() };
            let group = if all { Group { seen: Some(scene.seen_both()), ..scene.group(steps) } } else { scene.group(steps) };
            scene.pc.world().after(600, |w| {
                w.bring(window(300, "browser.exe", 1));
                w.paint(1, [0, 0, 1920, 1080], 250);
            });
            scene.pc.world().after(1000, move |w| {
                w.paint(1, [200, 200, 1200, 700], 90);
                up.store(true, Ordering::SeqCst);
            });
            let outcome = scene.carries_out(group);
            assert!(there.load(Ordering::SeqCst) && outcome.for_ai().contains("until something changed"), "{what}, {all}: {}", outcome.for_ai());
            assert!(scene.did().iter().all(|did| did == "click 1280,720") && outcome.screen == 1, "{what}, {all}: {:?} {}", scene.did(), outcome.for_ai());
        }
    }
}

/// “Exportera, och säg till när det är klart.” The person goes on in the chat on the other screen meanwhile.
#[test]
fn a_wait_goes_on_when_the_person_goes_to_another_window() {
    let scene = Scene::new();
    let group = scene.group(vec![wait_for(None, 8)]);
    scene.pc.world().after(500, |w| {
        w.person_presses();
        w.bring_id(200);
    });
    scene.pc.world().after(2500, |w| w.paint(0, [600, 300, 1400, 800], 30));
    let began = Instant::now();
    let outcome = scene.carries_out(group);
    assert!(began.elapsed() > Duration::from_millis(2500) && outcome.for_ai().contains("until something changed"), "{:?} {}", began.elapsed(), outcome.for_ai());
}

/// The installer shows that it begins, and then Windows asks. What the yes leads to comes a second after it.
#[test]
fn what_a_yes_leads_to_is_waited_for() {
    let scene = Scene::new();
    let up = Arc::new(AtomicBool::new(false));
    let there = up.clone();
    scene.leads_to(move |w, _| {
        let up = up.clone();
        w.paint(0, [600, 300, 700, 460], 120);
        w.after(400, |w| w.asks_permission = true);
        w.after(1500, |w| w.asks_permission = false);
        w.after(2600, move |w| {
            w.bring(window(300, "setup.exe", 0));
            w.paint(0, [500, 200, 1300, 800], 30);
            up.store(true, Ordering::SeqCst);
        });
    });
    let heard = scene.does(vec![click("Installera", 500.0, 500.0), wait_for(None, 8)]).for_ai();
    assert!(there.load(Ordering::SeqCst) && heard.contains("until something changed"), "{heard}");
}

/// “Spara ändringarna.” The button says “Sparat” after 0.4 seconds, or “Sparar…” stands somewhere for 0.7 seconds, and that
/// is all that happens. A button that only lights up for a while says nothing.
#[test]
fn a_wait_ends_when_something_small_says_that_its_done() {
    let button = [1230, 700, 160, 40];
    for (what, place, shades, ends) in [
        ("the button", button, [(0, 180), (400, 60)], true),
        ("a text that goes away", [40, 1350, 70, 16], [(60, 120), (760, 235)], true),
        ("a button that lights up", button, [(0, 180), (400, 235)], false),
    ] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some(("list", false));
        scene.finds(|_, at, _| a_button(160, at.unwrap()));
        scene.leads_to(move |w, _| for (after, shade) in shades {
            w.after(after, move |w| w.paint(0, place, shade));
        });
        let began = Instant::now();
        let heard = scene.does(vec![click("Spara", 500.0, 500.0), wait_for(None, 5)]).for_ai();
        assert_eq!((began.elapsed() < Duration::from_secs(4), heard.contains("until something changed")), (ends, ends), "{what}: {:?} {heard}", began.elapsed());
    }
}

/// The AI waits for only a second, and a word comes up in that time. It isn't still for long enough to be sure, but it's
/// there.
#[test]
fn a_short_wait_tells_that_something_small_has_changed() {
    for (after, small) in [(200, true), (5000, false)] {
        let scene = Scene::new();
        scene.leads_to(move |w, _| w.after(after, |w| w.paint(0, [1230, 760, 160, 20], 60)));
        let heard = scene.does(vec![click("Spara", 500.0, 500.0), wait_for(None, 1)]).for_ai();
        assert_eq!((heard.contains("Something small has changed"), heard.contains("nothing new came up")), (small, !small), "{heard}");
    }
    // “Följ” says “Följer” at once.
    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(100, |w| w.paint(0, [1200, 700, 160, 40], 60)));
    let heard = scene.does(vec![click("Följ", 500.0, 500.0), wait_for(None, 2)]).for_ai();
    assert!(heard.contains("Only what was clicked looks different now, so look"), "{heard}");
}

/// Ctrl+C in a terminal, and the program needs a moment to end.
#[test]
fn what_keys_that_end_something_lead_to_is_waited_for() {
    let scene = Scene::new();
    scene.pc.world().windows[0].app = "WindowsTerminal.exe";
    scene.pc.world().copying = None;
    scene.leads_to(|w, _| w.after(700, |w| w.paint(0, [40, 800, 400, 60], 60)));
    let outcome = scene.does(vec![press("ctrl+c")]);
    assert_eq!(outcome.effect, Some(Effect::Something), "{}", outcome.for_ai());
}

/// An answer in a chat is written a word at a time, and a page comes a part at a time. It may also open on the
/// other screen, or take the PC so much to do that each look at the screen takes 0.2 seconds.
#[test]
fn a_wait_goes_on_until_all_of_it_is_there() {
    let scene = Scene::new();
    let up = Arc::new(AtomicBool::new(false));
    let there = up.clone();
    scene.leads_to(move |w, _| {
        w.paint(0, [1500, 200, 600, 60], 60);
        for n in 0..30usize {
            let up = up.clone();
            w.after(300 + 100 * n as u64, move |w| {
                w.paint(0, [400 + n % 10 * 100, 400 + n / 10 * 30, 90, 16], 60);
                up.store(n == 29, Ordering::SeqCst);
            });
        }
    });
    let heard = scene.does(vec![press("enter"), wait_for(None, 10)]).for_ai();
    assert!(there.load(Ordering::SeqCst), "{heard}");

    let scene = Scene::new();
    let up = Arc::new(AtomicBool::new(false));
    let group = scene.group(vec![wait_for(None, 8)]);
    scene.pc.world().a_look_takes = Duration::from_millis(200);
    for n in 0..12usize {
        let up = up.clone();
        scene.pc.world().after(250 * n as u64, move |w| {
            w.paint(0, [300, 100 + 100 * n, 1500, 60], 60);
            up.store(n == 11, Ordering::SeqCst);
        });
    }
    let heard = scene.carries_out(group).for_ai();
    assert!(up.load(Ordering::SeqCst), "{heard}");

    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(400, |w| {
        w.bring(window(300, "browser.exe", 1));
        w.paint(1, [0, 0, 1920, 1080], 90);
    }));
    let began = Instant::now();
    let outcome = scene.does(vec![click("Läs mer", 500.0, 500.0), wait_for(None, 10)]);
    assert!(began.elapsed() < Duration::from_secs(5) && outcome.screen == 1, "{:?}: {}", began.elapsed(), outcome.for_ai());
}

#[test]
fn stop_has_the_last_word() {
    let scene = Scene::new();
    let cancel = scene.desk.cancel.clone();
    scene.finds(move |words, at, _| {
        cancel.store(true, Ordering::SeqCst);
        found(How::Name, words, at.unwrap())
    });
    let group = scene.group(vec![click("Skicka", 500.0, 500.0)]);
    let before = scene.bar.lock().unwrap().len();
    assert!(matches!(scene.desk.carry_out(&scene.cfg, &group), Err(Ended::Stopped)));
    std::thread::sleep(Duration::from_millis(50));
    assert!(scene.did().is_empty());
    assert!(scene.bar.lock().unwrap()[before..].iter().all(|said| !said.contains("Skicka")));
}

#[test]
fn what_was_begun_is_told_also_when_something_new_is_said() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_secs(5), window(300, "word.exe", 0)));
    let group = scene.group(vec![with("open", "word")]);
    let (over, began) = (group.over.clone(), Instant::now());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        over.store(true, Ordering::SeqCst);
    });
    let outcome = scene.carries_out(group);
    assert!(began.elapsed() < Duration::from_secs(2));
    assert!(outcome.for_ai().contains("Started “word”"), "{}", outcome.for_ai());
    assert_eq!(outcome.done.len(), 1);
}

#[test]
fn the_ai_hears_what_an_app_is_called_here() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("obs".into(), (Duration::from_millis(20), window(300, "obs64.exe", 0)));
    scene.pc.world().called = Some("OBS Studio".into());
    let told = scene.does(vec![with("open", "obs")]).for_ai();
    assert!(told.starts_with("Opened “OBS Studio” (the closest to “obs”)"), "{told}");
}

/// What comes next was meant for the app and not for its splash screen.
#[test]
fn nothing_is_typed_in_a_splash_screen() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("studio".into(), (Duration::from_millis(20), window(300, "studio.exe", 0)));
    scene.pc.world().splash = true;
    let outcome = scene.does(vec![with("open", "studio"), with("press", "ctrl+n"), with("type", "hej")]);
    assert_eq!(scene.did(), ["open studio"]);
    assert!(outcome.for_ai().contains("only a small window has come up so far"), "{}", outcome.for_ai());
}

// ------------------------------------------------------------ what is clicked

#[test]
fn the_field_the_ai_points_at_comes_before_its_words() {
    let scene = Scene::new();
    // The words stand above the field, and the field itself has another name.
    scene.finds(|words, at, _| match (words, at) {
        ("Namn", Some(at)) => found(How::Name, "Namn", at),
        (_, Some(at)) => found(How::Here, "", at),
        (words, None) => found(How::Text, words, (700, 480)),
    });
    let began = Instant::now();
    let outcome = scene.does(vec![click("Namn", 300.0, 300.0), write("Anna"), click("E-post", 300.0, 370.0), write("anna@example.com")]);
    assert_eq!(scene.did(), ["click 768,432", "type Anna", "click 768,533", "type anna@example.com"], "{}", outcome.for_ai());
    assert!(began.elapsed() < Duration::from_secs(6));
}

#[test]
fn a_menu_that_is_on_its_way_is_waited_for() {
    let scene = Scene::new();
    let since = Instant::now();
    scene.finds(move |words, at, _| match (words, at) {
        ("Arkiv", Some(at)) => found(How::Name, words, at),
        (_, None) if since.elapsed() > Duration::from_millis(1500) => found(How::Name, words, (400, 300)),
        (_, None) => nothing(),
        (_, Some(at)) => found(How::Other, "Rapport", at),
    });
    let outcome = scene.does(vec![click("Arkiv", 20.0, 20.0), click("Skriv ut", 100.0, 150.0)]);
    assert_eq!(scene.did().last().map(String::as_str), Some("click 400,300"), "{}", outcome.for_ai());
}

/// A group that begins with a click that the AI has had another look at.
fn after_a_look(scene: &Scene, look: Look, step: Step) -> Outcome {
    scene.carries_out(Group { look, ..scene.group(vec![step]) })
}

#[test]
fn only_an_enlarged_picture_lets_a_click_go_where_the_ai_points() {
    // It looked at the whole screen again, and points at the wrong thing.
    let scene = Scene::new();
    scene.finds(|_, at, exact| if exact { nothing() } else { found(How::Name, "Nyheter", (at.unwrap().0 - 300, at.unwrap().1)) });
    after_a_look(&scene, Look::Again, click("Nyheter", 500.0, 500.0));
    assert_eq!(scene.did(), ["click 980,720"]);

    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Other, "Inställningar", at.unwrap()));
    after_a_look(&scene, Look::Closely, click("kugghjul", 500.0, 500.0));
    assert_eq!(scene.did(), ["click 1280,720"], "nobody calls an icon what the app does");

    // Something almost called that is a little beside.
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Like, "Nyheter idag", (at.unwrap().0 + 60, at.unwrap().1)));
    after_a_look(&scene, Look::Closely, click("Nyheter", 500.0, 500.0));
    assert_eq!(scene.did(), ["click 1340,720"]);

    // With other words, nobody knows which picture the place is in.
    let scene = Scene::new();
    scene.finds(|words, at, _| if at == Some((1792, 288)) { found(How::Name, words, (1800, 290)) } else { nothing() });
    after_a_look(&scene, Look::Either(700.0, 200.0, false), click("Inställningar", 480.0, 510.0));
    assert_eq!(scene.did(), ["click 1800,290"]);
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Other, "Rapport", at.unwrap()));
    let outcome = after_a_look(&scene, Look::Either(700.0, 200.0, false), click("Inställningar", 480.0, 510.0));
    assert!(scene.did().is_empty());
    assert_eq!(outcome.closer.unwrap().1, Some(Area::around(0, 700.0, 200.0)), "where it most likely looked");
}

/// A button with only a picture on it has no name, but it's on the row that the AI told. Then it needs no closer look.
#[test]
fn a_picture_without_a_name_on_the_right_row_is_clicked_at_once() {
    let bin = || Step { beside: Some("Budget 2027".into()), ..click("papperskorg", 500.0, 500.0) };
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Beside, "", at.unwrap()));
    let outcome = scene.does(vec![bin()]);
    assert_eq!(scene.did(), ["click 1280,720"]);
    let told = outcome.for_ai();
    assert!(told.contains("beside “Budget 2027”") && told.contains("check the picture"), "{told}");

    // With other words, nobody knows which picture its place is in. The row is the same in both, but not the picture on it.
    let (near, far) = ((1792, 288), (1229, 734));
    let either = |finds: fn((i32, i32)) -> Answer| {
        let scene = Scene::new();
        scene.finds(move |_, at, _| finds(at.unwrap()));
        let outcome = after_a_look(&scene, Look::Either(700.0, 200.0, false), Step { beside: Some("Budget 2027".into()), ..click("soptunna", 480.0, 510.0) });
        (scene.did(), outcome.closer.is_some())
    };
    assert_eq!(either(|at| if at == (1792, 288) { found(How::Beside, "", at) } else { nothing() }), (vec![format!("click {},{}", near.0, near.1)], false));
    assert_eq!(either(|at| if at == (1229, 734) { found(How::Beside, "", at) } else { found(How::Other, "", at) }), (vec![format!("click {},{}", far.0, far.1)], false));
    assert_eq!(either(|at| found(How::Beside, "", at)), (vec![], true));
    // What says so itself is surer.
    assert_eq!(either(|at| if at == (1792, 288) { found(How::Beside, "", at) } else { found(How::Name, "Soptunna", at) }), (vec![format!("click {},{}", far.0, far.1)], false));
}

/// The AI has looked closely, and points at something on another row than the words that it gave. Glide never takes the one
/// on that row by itself. The AI looks once more, and then it's what it points at.
#[test]
fn a_click_that_seems_to_be_a_row_off_is_held_back_only_once() {
    let bin = || Step { beside: Some("Budget 2027".into()), ..click("papperskorg", 500.0, 500.0) };
    let a_row_off = |how: How, down: i32| move |_: &str, at: Option<(i32, i32)>, _: bool| {
        let (x, y) = at.unwrap();
        Answer { near: Some((x, y + down)), mark: Some((100, y + down)), ..found(how, "", (x, y)) }
    };
    for how in [How::Other, How::Text, How::Like, How::Here] {
        let scene = Scene::new();
        scene.finds(a_row_off(how, 72));
        let outcome = after_a_look(&scene, Look::Closely, bin());
        let told = outcome.for_ai();
        assert!(scene.did().is_empty() && outcome.held.is_some(), "{told}");
        // Both rows are in the next picture, 50 thousandths from each other.
        assert_eq!(outcome.closer.and_then(|(_, area)| area), Some(Area::around(0, 500.0, 525.0)));
        assert!(told.contains("another row than “Budget 2027”. If it’s the right one") && told.contains("on the row at y = 580 in"), "{told}");
        // It means what it points at.
        let outcome = scene.carries_out(Group { look: Look::Closely, held: outcome.held, ..scene.group(vec![bin()]) });
        assert_eq!(scene.did(), ["click 1280,720"], "{}", outcome.for_ai());
    }
    // Another wrong row than the one that it was told about gets a look, too.
    let scene = Scene::new();
    scene.finds(a_row_off(How::Other, 72));
    let held = after_a_look(&scene, Look::Closely, bin()).held;
    let other = Step { y: Some(450.0), ..bin() };
    let outcome = scene.carries_out(Group { look: Look::Closely, held: held.clone(), ..scene.group(vec![other]) });
    assert!(scene.did().is_empty() && outcome.held.is_some_and(|other| Some(other) != held));
    // And so does the same place for something else.
    let outcome = scene.carries_out(Group { look: Look::Closely, held, ..scene.group(vec![Step { beside: Some("Protokoll".into()), ..bin() }]) });
    assert!(scene.did().is_empty() && outcome.held.is_some());
    // Far from each other, the picture shows the right row.
    let scene = Scene::new();
    scene.finds(a_row_off(How::Other, 576));
    let outcome = after_a_look(&scene, Look::Closely, bin());
    assert_eq!(outcome.closer.and_then(|(_, area)| area), Some(Area::around(0, 500.0, 900.0)));
    // It hasn't looked closely before. It has been told about the place, since it can't see that in the next picture.
    let outcome = scene.does(vec![bin()]);
    let told = outcome.for_ai();
    assert!(scene.did().is_empty() && outcome.held.is_some() && told.contains("another row") && !told.contains("once more"), "{told}");
    assert_eq!(outcome.closer.and_then(|(_, area)| area), Some(Area::around(0, 500.0, 900.0)));
    // When it can, it gets to look closely first.
    let scene = Scene::new();
    scene.finds(a_row_off(How::Other, 72));
    assert!(scene.does(vec![bin()]).held.is_none());
}

/// The enlarged picture that the AI has already shows both rows. It gets the same one again, so that the same numbers go on
/// meaning the same place.
#[test]
fn the_same_numbers_go_on_meaning_the_same_place() {
    let scene = Scene::new();
    scene.finds(|_, at, _| Answer { near: at.map(|(x, y)| (x, y + 72)), ..found(How::Other, "", at.unwrap()) });
    let shown = Area::around(0, 500.0, 480.0);
    let (x, y) = shown.on_screen(400.0, 600.0);
    let bin = Step { beside: Some("Budget 2027".into()), ..click("papperskorg", x, y) };
    let area = after_a_look(&scene, Look::Enlarged(400.0, 600.0), bin.clone()).closer.unwrap().1.unwrap();
    assert!((area.x - shown.x).abs() < 0.01 && (area.y - shown.y).abs() < 0.01, "{area:?}");
    // At the edge of it, the other row is outside.
    let (x, y) = shown.on_screen(400.0, 900.0);
    let area = after_a_look(&scene, Look::Enlarged(400.0, 900.0), Step { x: Some(x), y: Some(y), ..bin }).closer.unwrap().1.unwrap();
    assert!((area.y - shown.y).abs() > 10.0, "{area:?}");
}

/// An AI asks for the same click until something is done. `points` gets the enlarged picture that it sees, or nothing when that is
/// the whole screen, and says which numbers it gives. Without any, it asks for the whole screen again. Returns how many times it asked.
fn goes_on_asking(scene: &Scene, step: &Step, mut points: impl FnMut(Option<Area>) -> Option<(f64, f64)>) -> usize {
    let (mut doubt, mut held, mut held_back) = (None::<crate::live::Doubt>, None, Vec::new());
    for times in 1..=10 {
        let Some(sent) = points(doubt.as_ref().and_then(|doubt| doubt.area)) else {
            doubt = None;
            continue;
        };
        let mut steps = vec![Step { x: Some(sent.0), y: Some(sent.1), ..step.clone() }];
        let look = match doubt.as_mut().map(|doubt| doubt.read(&mut steps, Instant::now())) {
            None => Look::Far,
            Some(Ok(look)) => look,
            Some(Err(_)) => continue,
        };
        let outcome = scene.carries_out(Group { look, held: held.clone(), held_back: held_back.clone(), ..scene.group(steps) });
        if !scene.did().is_empty() {
            return times;
        }
        held = outcome.held.clone().or(held);
        held_back.extend(outcome.held_back);
        doubt = outcome.closer.map(|(step, area)| crate::live::Doubt { step, sent, area, at: Instant::now(), told: false });
    }
    panic!("nothing was clicked: {held:?}");
}

/// An AI that is sure of its place gets there in the end, whether it does as it's told or sends the same numbers all the time.
#[test]
fn nothing_is_refused_for_ever() {
    let bin = Step { beside: Some("Protokoll".into()), ..click("papperskorg", 0.0, 0.0) };
    let place = (882.0, 145.0);
    // Where that is in an enlarged picture, if it can be seen there.
    let as_told = move |area: Option<Area>| {
        let Some(area) = area else { return Some(place) };
        let inside = |at: f64, from: f64| Some((at - from) * 1000.0 / area.size).filter(|at| (0.0..=1000.0).contains(at));
        inside(place.0, area.x).zip(inside(place.1, area.y))
    };
    // The words are on a row that is far away or close by, and something is at the place or not.
    for (near, something) in [((2258, 660), true), ((2258, 270), true), ((2258, 660), false), ((300, 209), false)] {
        let scene = || {
            let scene = Scene::new();
            scene.finds(move |_, at, _| Answer { near: Some(near), several: 2, ..if something { found(How::Other, "", at.unwrap()) } else { nothing() } });
            scene
        };
        let (does_as_told, sends_the_same) = (scene(), scene());
        let times = [goes_on_asking(&does_as_told, &bin, as_told), goes_on_asking(&sends_the_same, &bin, |_| Some(place))];
        assert!(times.iter().all(|times| *times <= 6), "{near:?} {something}: {times:?}");
        for scene in [does_as_told, sends_the_same] {
            let did = scene.did();
            let at: Vec<i32> = did[0].trim_start_matches("click ").split(',').map(|n| n.parse().unwrap()).collect();
            assert!((at[0] - 2258).abs() <= 2 && (at[1] - 209).abs() <= 2, "{near:?} {something}: {did:?}");
        }
    }
}

/// Near an edge of the screen, what it points at isn't in the middle of the enlarged picture. The same numbers on the whole
/// screen are another picture on the same row, and nothing that has a name.
#[test]
fn a_place_in_the_enlarged_picture_isnt_one_on_the_whole_screen() {
    let scene = Scene::new();
    scene.finds(|_, at, _| match at {
        Some((2460, 590)) => found(How::Other, "", (2460, 590)),
        Some(at) => found(How::Beside, "", at),
        None => nothing(),
    });
    let bin = Step { beside: Some("Budget 2027".into()), ..click("papperskorg", 961.0, 410.0) };
    let outcome = after_a_look(&scene, Look::Enlarged(870.0, 500.0), bin);
    assert_eq!(scene.did(), ["click 2460,590"], "{}", outcome.for_ai());
}

/// “Tre prickar” brings up a menu with “Ta bort” in it, a moment later. The AI doesn't know where that comes up, so it gives
/// the place of the dots once more.
#[test]
fn the_dots_that_were_clicked_arent_what_is_in_their_menu() {
    let on = |words: &str, beside: &str, y: f64| Step { beside: Some(beside.into()), ..click(words, 882.0, y) };
    let slow_menu = |allow_all: bool, steps: Vec<Step>| {
        let scene = if allow_all { Scene::new() } else { Scene::careful() };
        let shown = Arc::new(Mutex::new(None::<Instant>));
        let clicked = shown.clone();
        scene.leads_to(move |_, did| if did.starts_with("click") { clicked.lock().unwrap().get_or_insert_with(Instant::now); });
        scene.finds(move |words, at, _| {
            let is_up = shown.lock().unwrap().is_some_and(|since| since.elapsed() > Duration::from_millis(700));
            match (words, at) {
                ("Ta bort", _) if is_up => found(How::Name, words, (2100, 700)),
                (_, None) => nothing(),
                (_, Some(at)) => Answer { found: found(How::Beside, "", at).found.map(|dots| FoundControl { left: at.0 - 20, top: at.1 - 20, width: 40, height: 40, ..dots }), ..nothing() },
            }
        });
        scene.does(steps);
        scene.did()
    };
    let (dots, remove) = (|| on("tre prickar", "Budget 2027", 400.0), || on("Ta bort", "Budget 2027", 401.0));
    assert_eq!(slow_menu(true, vec![dots(), remove()]), ["click 2258,576", "click 2100,700"]);
    // Nobody can be asked about what hasn't come up yet.
    assert_eq!(slow_menu(false, vec![dots(), remove()]), ["click 2258,576"]);
    // Two stars on two rows are two things, and a press more on the same arrow is meant.
    let stars = vec![on("stjärna", "Budget 2026", 300.0), on("stjärna", "Budget 2027", 400.0)];
    assert_eq!(slow_menu(true, stars), ["click 2258,432", "click 2258,576"]);
    let twice = vec![on("nästa bild", "Bilder", 300.0), on("nästa bild", "Bilder", 300.0)];
    assert_eq!(slow_menu(true, twice), ["click 2258,432", "click 2258,432"]);
    // It guesses that the menu comes up beside the dots, where there is a star.
    let star = Step { x: Some(860.0), ..remove() };
    assert_eq!(slow_menu(true, vec![dots(), star]), ["click 2258,576", "click 2100,700"]);
}

/// The box on the row is ticked, and that gives the row another color. A folder is called “Papperskorg”. It has been there all the
/// time, so it's nothing that the tick has brought up.
#[test]
fn a_folder_with_that_name_isnt_the_bin_on_the_row() {
    let scene = Scene::new();
    scene.leads_to(|w, _| w.paint(0, [300, 540, 2200, 72], 150));
    scene.finds(|words, at, _| match (words, at) {
        ("Välj", Some(at)) => found(How::Name, words, at),
        (_, Some(at)) => found(How::Beside, "", at),
        (_, None) => found(How::Name, "Papperskorg", (120, 900)),
    });
    let on = |words: &str, x: f64| Step { beside: Some("Budget 2027".into()), ..click(words, x, 400.0) };
    let outcome = scene.does(vec![on("Välj", 150.0), on("papperskorg", 882.0)]);
    assert!(scene.did() == ["click 384,576"] && outcome.closer.is_some(), "{:?}: {}", scene.did(), outcome.for_ai());
    // After something on another row, there is no menu to wait for.
    scene.does(vec![Step { beside: Some("Avtal".into()), ..on("Välj", 150.0) }, on("papperskorg", 882.0)]);
    assert_eq!(scene.did(), ["click 384,576", "click 384,576", "click 2258,576"]);
}

/// The AI saw a cross on her row while someone wrote there. Now the row is saved, and the bin is back in the same place.
#[test]
fn a_picture_without_a_name_has_to_look_as_the_ai_saw_it() {
    for look in [Look::Far, Look::Closely] {
        let scene = Scene::new();
        scene.finds(|_, at, _| at.map_or_else(nothing, |at| found(How::Beside, "", at)));
        scene.pc.world().paint(0, [2184, 344, 32, 32], 120);
        let group = Group { look, ..scene.group(vec![Step { beside: Some("Karin Ek".into()), ..click("Avbryt", 859.0, 250.0) }]) };
        scene.pc.world().paint(0, [0, 330, 2560, 60], 60);
        scene.pc.world().paint(0, [2184, 344, 32, 32], 235);
        let outcome = scene.carries_out(group);
        assert!(scene.did().is_empty() && outcome.for_ai().contains("has changed there"), "{look:?} {:?}: {}", scene.did(), outcome.for_ai());
    }
}

/// She is in two lists on the same page. What the AI hears is about the one in its picture.
#[test]
fn the_ai_hears_about_the_row_where_it_points() {
    let bin = || Step { beside: Some("Karin Ek".into()), ..click("papperskorg", 306.0, 555.0) };
    for steps in [vec![bin()], vec![click("Medlemmar", 100.0, 100.0), bin()]] {
        let scene = Scene::new();
        scene.finds(|words, at, _| match at {
            Some(at) if words == "Medlemmar" => found(How::Name, words, at),
            Some(at) => Answer { mark: Some((71, 800)), ..found(How::Other, "", at) },
            None => Answer { mark: Some((71, 650)), ..nothing() },
        });
        let heard = scene.does(steps).for_ai();
        assert!(heard.contains("on the row at y = 500 in"), "{heard}");
    }
}

/// In an enlarged part of the screen, nobody sees what the rows are called when that stands far to the left. So the AI
/// hears where it is.
#[test]
fn the_ai_hears_which_row_it_is_in_the_enlarged_picture() {
    let told = |mark: Option<(i32, i32)>, beside: &str| {
        let scene = Scene::new();
        scene.finds(move |_, at, _| Answer { mark, ..found(How::Other, "", at.unwrap()) });
        let outcome = scene.does(vec![Step { beside: Some(beside.into()).filter(|b: &String| !b.is_empty()), ..click("papperskorg", 500.0, 500.0) }]);
        assert!(scene.did().is_empty() && outcome.closer.is_some());
        outcome.for_ai()
    };
    // The picture is 300 thousandths of the screen, with the place in the middle.
    let row = told(Some((100, 720)), "Budget 2027");
    assert!(row.contains("“Budget 2027” is further to the left, on the row at y = 500 in"), "{row}");
    let row = told(Some((2500, 763)), "Budget 2027");
    assert!(row.contains("“Budget 2027” is further to the right, on the row at y = 600 in"), "{row}");
    let seen = told(Some((1280, 634)), "Budget 2027");
    assert!(seen.contains("“Budget 2027” is at (500, 300) in"), "{seen}");
    // Not what the step before it was looked for.
    let scene = Scene::new();
    scene.finds(|words, at, _| match words {
        "Spara" => Answer { mark: Some((100, 720)), ..found(How::Name, words, at.unwrap()) },
        _ => nothing(),
    });
    let beside = |step: Step, beside: &str| Step { beside: Some(beside.into()), ..step };
    let group = Group { look: Look::Far, ..scene.group(vec![beside(click("Spara", 500.0, 500.0), "Budget 2026"), beside(Step { target: None, ..click("", 500.0, 500.0) }, "Budget 2027")]) };
    scene.pc.world().paint(0, [1000, 700, 600, 60], 40);
    let outcome = scene.carries_out(group);
    let after_another = outcome.for_ai();
    assert!(outcome.closer.is_some() && !after_another.contains("Budget 2027"), "{after_another}");
    // It says nothing about where to point when it isn't level with anything there.
    assert!(!told(Some((100, 100)), "Budget 2027").contains("Budget 2027"));
    assert!(!told(None, "Budget 2027").contains("Budget 2027"));
}

#[test]
fn a_row_that_has_moved_since_the_closer_look_is_left_alone() {
    let bin = |_: &str, at: Option<(i32, i32)>, _| found(How::Other, "", at.unwrap());
    let scene = Scene::new();
    scene.finds(bin);
    let group = Group { look: Look::Closely, ..scene.group(vec![click("papperskorg", 500.0, 500.0)]) };
    scene.pc.world().paint(0, [1000, 700, 600, 60], 40);
    let outcome = scene.carries_out(group);
    assert!(scene.did().is_empty() && outcome.closer.is_some_and(|(_, area)| area.is_some()));
    // Also when the AI has heard that it was grey before that. This is something else.
    let scene = Scene::new();
    scene.finds(|_, at, _| in_grey(found(How::Other, "", at.unwrap())));
    let closely = |held_back: Vec<HeldBack>| Group { look: Look::Closely, held_back, ..scene.group(vec![click("papperskorg", 500.0, 500.0)]) };
    let group = closely(scene.carries_out(closely(Vec::new())).held_back.into_iter().collect());
    scene.pc.world().paint(0, [1000, 700, 600, 60], 40);
    let outcome = scene.carries_out(group);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("the screen has changed there"), "{:?} {}", scene.did(), outcome.for_ai());

    // A film never looks the same, and can be clicked anyway.
    let scene = Scene::new();
    scene.finds(bin);
    scene.pc.world().film = Some((0, [800, 500, 900, 500]));
    let group = Group { look: Look::Closely, ..scene.group(vec![click("spela", 500.0, 500.0)]) };
    scene.carries_out(group);
    assert_eq!(scene.did(), ["click 1280,720"]);
}

/// A film plays right beside an icon without words, and doesn't touch it.
#[test]
fn an_icon_beside_a_film_can_be_clicked() {
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Other, "", at.unwrap()));
    scene.pc.world().film = Some((0, [1340, 600, 500, 300]));
    let group = Group { look: Look::Closely, ..scene.group(vec![click("hjärta", 500.0, 500.0)]) };
    let outcome = scene.carries_out(group);
    assert_eq!(scene.did(), ["click 1280,720"], "{}", outcome.for_ai());
}

/// Something right beside the icon changes now and then, such as a clock or a chart. That
/// looks like a row that has moved, but only once.
#[test]
fn an_icon_beside_a_clock_is_held_back_only_once() {
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Other, "", at.unwrap()));
    let looks_closely = |held_back: Option<HeldBack>, y: f64, shade: u8| {
        let group = Group { look: Look::Closely, held_back: held_back.into_iter().collect(), ..scene.group(vec![click("hjärta", 500.0, y)]) };
        scene.pc.world().paint(0, [1340, 600, 500, 300], shade);
        scene.carries_out(group)
    };
    let outcome = looks_closely(None, 500.0, 160);
    assert!(scene.did().is_empty() && outcome.held_back.is_some() && outcome.closer.is_some(), "{}", outcome.for_ai());
    // Another one hasn't been held back yet.
    let another = looks_closely(outcome.held_back.clone(), 550.0, 100);
    assert!(scene.did().is_empty() && another.closer.is_some(), "{:?} {}", scene.did(), another.for_ai());
    let outcome = looks_closely(outcome.held_back, 502.0, 40);
    assert_eq!(scene.did(), ["click 1280,723"], "{}", outcome.for_ai());
}

/// A picture without a name is only known by how its place looks, also when another one has been held back.
#[test]
fn a_changed_picture_is_held_back_by_itself() {
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Beside, "", at.unwrap()));
    let looks_closely = |held_back: Vec<HeldBack>, y: f64, shade: u8| {
        let bin = Step { beside: Some("Budget 2027".into()), ..click("papperskorg", 500.0, y) };
        let group = Group { look: Look::Closely, held_back, ..scene.group(vec![bin]) };
        scene.pc.world().paint(0, [1240, 600, 500, 300], shade);
        scene.carries_out(group)
    };
    let held: Vec<HeldBack> = looks_closely(Vec::new(), 500.0, 160).held_back.into_iter().collect();
    assert!(scene.did().is_empty() && held.len() == 1);
    let another = looks_closely(held.clone(), 550.0, 100);
    assert!(scene.did().is_empty() && another.closer.is_some(), "{:?} {}", scene.did(), another.for_ai());
    let outcome = looks_closely(held, 500.0, 40);
    assert_eq!(scene.did(), ["click 1280,720"], "{}", outcome.for_ai());
}

fn send(step: Step) -> Step {
    Step { effect: Some("send".into()), ..step }
}

/// “Exportera, vänta tills det är klart och skicka.” What comes up is “Klar om 3 minuter”, and the AI has to read that first.
#[test]
fn nothing_more_is_done_before_a_longer_text_has_been_read() {
    let scene = Scene::new();
    let since = Instant::now();
    scene.finds(move |words, at, _| match at {
        Some(at) => found(How::Name, words, at),
        None if since.elapsed() > Duration::from_millis(900) => Answer { in_a_text: vec![(700, 480)], ..Default::default() },
        None => nothing(),
    });
    let outcome = scene.does(vec![click("Exportera", 500.0, 500.0), wait_for(Some("Klar"), 8), send(click("Skicka", 500.0, 700.0))]);
    assert!(scene.did() == ["click 1280,720"] && outcome.for_ai().contains("so read it before you go on"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// “Skicka” is grey, since something has to be written first. Nobody is asked about a click that does
/// nothing.
#[test]
fn a_grey_button_is_told_about_and_not_clicked() {
    for scene in [Scene::new(), Scene::careful()] {
        scene.finds(|words, at, _| in_grey(found(How::Name, words, at.unwrap())));
        let outcome = scene.does(vec![send(click("Skicka", 500.0, 500.0))]);
        let heard = outcome.for_ai();
        assert!(scene.did().is_empty() && scene.asked.lock().unwrap().is_empty(), "{:?} {heard}", scene.did());
        assert!(heard.contains("“Skicka”") && heard.contains("greyed out") && !heard.contains("weren’t done"), "{heard}");
        assert!(outcome.closer.is_some_and(|(_, area)| area.is_none()), "{heard}");
        // An app may be wrong about it, and then the AI may ask for it once more. But not for another one, and not
        // when something has been done in between.
        let again = |steps: Vec<Step>| scene.carries_out(Group { held_back: outcome.held_back.clone().into_iter().collect(), ..scene.group(steps) }).for_ai();
        let heard = again(vec![send(click("Skicka", 500.0, 600.0))]);
        assert!(scene.did().is_empty() && heard.contains("greyed out"), "{:?} {heard}", scene.did());
        let heard = again(vec![press("down"), click("Skicka", 500.0, 500.0)]);
        assert!(scene.did() == ["press down in 100"] && heard.contains("greyed out"), "{:?} {heard}", scene.did());
        let wait = Step { action: "wait".into(), seconds: Some(1), effect: Some("none".into()), ..Default::default() };
        let heard = again(vec![wait, send(click("Skicka", 500.0, 500.0)), click("Klar", 500.0, 700.0)]);
        assert!(scene.did()[1..] == ["click 1280,720"] && heard.contains("Didn’t click “Klar” yet"), "{:?} {heard}", scene.did());
    }
    // The menu that comes up says more about a grey one.
    let scene = Scene::new();
    scene.finds(|words, at, _| in_grey(found(How::Name, words, at.unwrap())));
    scene.does(vec![Step { action: "right_click".into(), ..click("Klistra in", 500.0, 500.0) }]);
    assert_eq!(scene.did(), ["right click 1280,720"]);
}

/// A wide button is grey, and the app is wrong. The AI points at another part of it the second time.
#[test]
fn a_wide_button_is_held_back_only_once() {
    let scene = Scene::new();
    let wide = |left: i32, width: i32, at: (i32, i32)| {
        let mut it = in_grey(found(How::Name, "Fortsätt till betalning", at));
        let thing = it.found.as_mut().unwrap();
        (thing.left, thing.top, thing.width, thing.height) = (left, 696, width, 48);
        it
    };
    scene.finds(move |_, at, _| wide(980, 600, at.unwrap()));
    let outcome = scene.does(vec![click("Fortsätt till betalning", 480.0, 500.0)]);
    assert!(scene.did().is_empty() && outcome.held_back.is_some(), "{}", outcome.for_ai());
    let again = |held_back: Option<HeldBack>, x: f64| scene.carries_out(Group { held_back: held_back.into_iter().collect(), ..scene.group(vec![click("Fortsätt till betalning", x, 500.0)]) });
    let outcome = again(outcome.held_back, 520.0);
    assert_eq!(scene.did(), ["click 1331,720"], "{}", outcome.for_ai());
    // Two that lie side by side aren't the same one.
    let scene = Scene::new();
    scene.finds(move |_, at, _| if at.unwrap().0 < 1280 { wide(980, 290, at.unwrap()) } else { wide(1290, 290, at.unwrap()) });
    let outcome = scene.does(vec![click("Fortsätt till betalning", 480.0, 500.0)]);
    let outcome = scene.carries_out(Group { held_back: outcome.held_back.into_iter().collect(), ..scene.group(vec![click("Fortsätt till betalning", 520.0, 500.0)]) });
    assert!(scene.did().is_empty() && outcome.for_ai().contains("greyed out"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Someone helps with the box that wakes “Nästa”, just as Glide waits for that.
#[test]
fn the_person_goes_first_also_while_a_grey_button_is_waited_for() {
    for scene in [Scene::new(), Scene::careful()] {
        let (pc, (looks, looked)) = (scene.pc.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || if looked.recv().is_ok() {
            std::thread::sleep(Duration::from_millis(100));
            pc.world().person_presses();
        });
        let mut since = None;
        scene.finds(move |words, at, _| {
            let since = *since.get_or_insert_with(|| {
                let _ = looks.send(());
                Instant::now()
            });
            let it = found(How::Name, words, at.unwrap());
            if since.elapsed() < Duration::from_millis(250) { in_grey(it) } else { it }
        });
        let heard = scene.does(vec![click("Nästa", 500.0, 500.0)]).for_ai();
        assert!(scene.did().is_empty() && heard.contains("The person used the mouse"), "{}: {:?} {heard}", scene.cfg.allow_all, scene.did());
    }
}

/// “Skriv hej och skicka det.” The page only wakes the button a while after the text.
#[test]
fn a_button_that_wakes_up_after_the_text_is_waited_for() {
    for scene in [Scene::new(), Scene::careful()] {
        let awake = Arc::new(AtomicBool::new(false));
        let wakes = awake.clone();
        scene.leads_to(move |w, did| {
            let wakes = wakes.clone();
            if did.starts_with("click") && !wakes.load(Ordering::SeqCst) {
                w.did.push("in vain".into());
            }
            w.after(900, move |_| wakes.store(true, Ordering::SeqCst));
        });
        scene.finds(move |words, at, _| {
            let it = found(How::Name, words, at.unwrap());
            if awake.load(Ordering::SeqCst) { it } else { in_grey(it) }
        });
        let outcome = scene.does(vec![write("Hej!"), send(click("Skicka", 500.0, 500.0))]);
        assert_eq!(scene.did(), ["type Hej!", "click 1280,720"], "{}", outcome.for_ai());
        assert_eq!(scene.asked.lock().unwrap().len(), usize::from(!scene.cfg.allow_all));
    }
}

/// “Betala räkningen från Telia.” That one is being paid already, so its “Betala” is grey. While Glide waits for it, it goes away,
/// and the one from the landlord moves up to the same place, with a “Betala” of its own.
#[test]
fn another_row_isnt_clicked_when_the_grey_one_goes_away() {
    for scene in [Scene::new(), Scene::careful()] {
        let moved = Arc::new(AtomicBool::new(false));
        let moves = moved.clone();
        scene.finds(move |words, at, _| {
            let it = found(How::Name, words, at.unwrap());
            if words == "Betala" && !moved.load(Ordering::SeqCst) { in_grey(it) } else { it }
        });
        scene.leads_to(move |w, did| if did == "click 1280,288" {
            w.paint(0, [300, 700, 2000, 40], 150);
            let moves = moves.clone();
            w.after(1500, move |w| {
                moves.store(true, Ordering::SeqCst);
                w.paint(0, [300, 700, 2000, 40], 90);
            });
        });
        let pay = Step { effect: Some("pay".into()), ..click("Betala", 500.0, 500.0) };
        let outcome = scene.does(vec![click("Obetalda", 500.0, 200.0), pay]);
        assert!(scene.did() == ["click 1280,288"] && outcome.for_ai().contains("It may be another one now"), "{:?} {}", scene.did(), outcome.for_ai());
    }
}

/// The same when the AI waits for it before it clicks, whether it has heard that it's grey or has only seen it. A yes to the first
/// bill is no yes to another one either.
#[test]
fn another_row_isnt_clicked_after_a_wait_for_the_grey_one() {
    for (scene, has_heard) in [(Scene::new(), true), (Scene::careful(), true), (Scene::careful(), false)] {
        scene.pc.world().paint(0, [300, 700, 2000, 40], 150);
        let moved = Arc::new(AtomicBool::new(false));
        let moves = moved.clone();
        scene.finds(move |words, at, _| {
            let it = found(How::Name, words, at.unwrap_or((1280, 720)));
            if moved.load(Ordering::SeqCst) { it } else { in_grey(it) }
        });
        let pay = || Step { effect: Some("pay".into()), ..click("Betala", 500.0, 500.0) };
        let mut held_back: Vec<HeldBack> = scene.does(vec![pay()]).held_back.into_iter().filter(|_| has_heard).collect();
        let group = scene.group(vec![wait_for(Some("Betala"), 6), pay()]);
        scene.pc.world().after(1200, move |w| {
            moves.store(true, Ordering::SeqCst);
            w.paint(0, [300, 700, 2000, 40], 90);
        });
        let outcome = scene.carries_out(Group { held_back: held_back.clone(), ..group });
        assert!(scene.did().is_empty(), "{:?} {}", scene.did(), outcome.for_ai());
        // It has seen the new one now, and may want that.
        held_back.extend(outcome.held_back);
        let outcome = scene.carries_out(Group { held_back, ..scene.group(vec![wait_for(None, 1), pay()]) });
        assert_eq!(scene.did(), ["click 1280,720"], "{}", outcome.for_ai());
    }
}

/// “Skicka” is grey until the file is there. The AI waits for it by its words before it clicks, and the person says yes.
#[test]
fn a_yes_holds_when_the_button_wakes_up() {
    let scene = Scene::careful();
    let button = [1240, 708, 80, 24];
    scene.pc.world().paint(0, button, 200);
    let awake = Arc::new(AtomicBool::new(false));
    let wakes = awake.clone();
    scene.finds(move |words, _, _| {
        let it = found(How::Name, words, (1280, 720));
        if awake.load(Ordering::SeqCst) { it } else { in_grey(it) }
    });
    scene.pc.world().after(1500, move |w| {
        wakes.store(true, Ordering::SeqCst);
        w.paint(0, button, 60);
    });
    let heard = scene.does(vec![wait_for(Some("Skicka"), 5), send(click("Skicka", 500.0, 500.0))]).for_ai();
    assert!(scene.asked.lock().unwrap().len() == 1 && scene.did() == ["click 1280,720"], "{:?} {heard}", scene.did());
}

/// “Öppna Outlook och skriv ett mejl.” It says “Inkorg (3)” there, on the screen that the AI sees or on the other one.
#[test]
fn a_number_after_the_words_doesnt_matter() {
    for screen in [0, 1] {
        let scene = Scene::new();
        scene.pc.world().apps.insert("outlook".into(), (Duration::from_millis(400), window(300, "outlook.exe", screen)));
        let up = Arc::new(AtomicBool::new(false));
        let there = up.clone();
        scene.leads_to(move |w, did| match did {
            "open outlook" => {
                let up = up.clone();
                w.after(390, move |w| {
                    w.paint(screen, [500, 280, 400, 40], 40);
                    up.store(true, Ordering::SeqCst);
                });
            }
            "press ctrl+n in 300" => w.windows[0].field = Some(("new", true)),
            _ => {}
        });
        scene.finds(move |_, _, _| if there.load(Ordering::SeqCst) { found(How::Like, "Inkorg (3)", (700 + 2560 * screen as i32, 300)) } else { nothing() });
        let open = Step { action: "open".into(), text: Some("outlook".into()), ..Default::default() };
        let heard = scene.does(vec![open, wait_for(Some("Inkorg"), 6), press("ctrl+n"), write("Hej Anna")]).for_ai();
        assert_eq!(scene.typed(300), "Hej Anna", "screen {}: {:?} {heard}", screen + 1, scene.did());
    }
}

/// “Exportera som PDF” in a menu, which goes away at once. And it said “Klar” already, since the last time.
#[test]
fn what_was_there_before_isnt_what_was_waited_for() {
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("list", false));
    scene.pc.world().paint(0, [100, 60, 360, 420], 180);
    scene.finds(|words, at, _| {
        let mut it = found(How::Name, words, at.unwrap());
        it.found.iter_mut().for_each(|it| it.menu = true);
        it
    });
    let up = Arc::new(AtomicBool::new(false));
    let there = up.clone();
    scene.leads_to(move |w, _| {
        let up = up.clone();
        w.after(80, |w| w.paint(0, [100, 60, 360, 420], 235));
        w.after(2500, move |w| {
            w.paint(0, [600, 300, 1400, 800], 30);
            up.store(true, Ordering::SeqCst);
        });
    });
    let heard = scene.does(vec![click("Exportera som PDF", 100.0, 200.0), wait_for(None, 8)]).for_ai();
    assert!(there.load(Ordering::SeqCst), "{heard}");
    let scene = Scene::new();
    scene.finds(|words, at, _| found(How::Name, words, at.unwrap_or((700, 480))));
    let heard = scene.does(vec![click("Kör", 500.0, 500.0), wait_for(Some("Klar"), 8), send(click("Skicka", 500.0, 700.0))]).for_ai();
    assert!(scene.did() == ["click 1280,720"] && heard.contains("was there at once"), "{:?} {heard}", scene.did());
}

/// Every row has the same button, and the AI says which row it means.
#[test]
fn what_stands_beside_a_button_is_looked_for_too() {
    let edit = |beside: Option<&str>| Step { beside: beside.map(str::to_string), ..click("Redigera", 500.0, 500.0) };
    for (beside, told) in [(Some(" Karin Ek "), "Karin Ek"), (Some("…"), ""), (None, "")] {
        let scene = Scene::new();
        scene.does(vec![edit(beside)]);
        assert_eq!(scene.pc.world().beside, told);
        // A thing that is dragged may be on every row, too.
        scene.pc.world().beside.clear();
        scene.does(vec![Step { action: "drag".into(), to_x: Some(700.0), to_y: Some(300.0), ..edit(beside) }]);
        assert_eq!(scene.pc.world().beside, told);
    }
}

/// An AI may point ten rows wrong in a long list. Then it gets to look closer at the row that
/// it named, and not at the one where it pointed.
#[test]
fn a_closer_look_is_where_the_words_say_that_the_thing_is() {
    let scene = Scene::new();
    // Its place is (1280, 432), and the one it means is at 80% of the height.
    scene.finds(|_, _, _| Answer { several: 2, near: Some((1280, 1152)), ..Default::default() });
    let edit = Step { beside: Some("Karin Ek".into()), ..click("Redigera", 500.0, 300.0) };
    let outcome = scene.does(vec![edit]);
    let area = outcome.closer.as_ref().and_then(|(_, area)| *area).unwrap();
    assert!((area.y..area.y + area.size).contains(&800.0) && !(area.y..area.y + area.size).contains(&300.0), "{area:?}");
    assert!(scene.did().is_empty() && outcome.for_ai().contains("beside “Karin Ek”"), "{}", outcome.for_ai());
}

/// The AI copies what is written on a button, also when it's only a sign.
#[test]
fn a_sign_on_a_button_is_looked_for_like_other_words() {
    for sign in ["×", "⋮", "…", "←", "▶", "+", "X"] {
        let scene = Scene::new();
        scene.finds(|words, at, _| at.map_or_else(nothing, |(x, y)| found(How::Name, words, (x - 128, y))));
        scene.does(vec![click(sign, 500.0, 500.0)]);
        assert_eq!(scene.did(), ["click 1152,720"], "{sign}");
    }
}

/// The AI points at something on screen 1, and the only thing with that name is on screen 2.
#[test]
fn a_click_never_goes_to_a_screen_the_ai_doesnt_see() {
    let scene = Scene::new();
    scene.finds(|words, _, _| found(How::Name, words, (2600, 432)));
    let outcome = scene.does(vec![click("Meny", 980.0, 300.0)]);
    assert!(scene.did().is_empty() && outcome.closer.is_some(), "{:?} {}", scene.did(), outcome.for_ai());
}

/// A download is on the screen that the AI has gone to, and the person works on the other.
#[test]
fn a_wait_also_looks_on_the_screen_that_the_ai_sees() {
    let scene = Scene::new();
    // The words are in the middle of the chat, on screen 2.
    scene.finds(|words, at, _| if at.is_some_and(|(x, _)| x >= 2560) { found(How::Text, words, at.unwrap()) } else { nothing() });
    let wait = Step { action: "wait".into(), target: Some("Klart".into()), seconds: Some(2), ..Default::default() };
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![wait.clone()]) });
    assert!(outcome.for_ai().contains("“Klart” was there at once"), "{}", outcome.for_ai());
    let outcome = scene.does(vec![wait]);
    assert!(outcome.for_ai().contains("hasn’t come up"), "{}", outcome.for_ai());
}

/// Glide's own bar may lie on the button that has the number, or that the AI points at. When
/// someone says “klicka”, they mean where the pointer is.
#[test]
fn a_click_goes_through_glides_own_window() {
    for (origin, through) in [(Origin::Model, true), (Origin::NumberedClick, true), (Origin::LocalCommand, false)] {
        let scene = Scene::new();
        scene.carries_out(Group { origin, ..scene.group(vec![click("", 500.0, 500.0)]) });
        assert_eq!(scene.did(), ["click 1280,720"], "{origin:?}");
        assert_eq!(scene.pc.world().let_through.contains(&(1280, 720)), through, "{origin:?}");
    }
}

/// The only “Arkiv” near the edge is on the next screen.
#[test]
fn nothing_is_dragged_to_another_screen_by_mistake() {
    let scene = Scene::new();
    scene.finds(|words, at, _| found(How::Name, words, if words == "Arkiv" { (2600, 432) } else { at.unwrap() }));
    let outcome = scene.does(vec![drag(("rapport.docx", 200.0, 300.0), ("Arkiv", 980.0, 300.0))]);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("another screen"), "{:?}: {}", scene.did(), outcome.for_ai());
}

#[test]
fn nothing_is_dragged_when_something_else_is_there() {
    let things = |scene: &Scene, end: fn((i32, i32)) -> Answer| {
        scene.finds(move |words, at, _| if words == "rapport.docx" { found(How::Name, words, at.unwrap()) } else { end(at.unwrap()) });
    };
    let step = || drag(("rapport.docx", 200.0, 300.0), ("Arkiv", 600.0, 300.0));
    let scene = Scene::new();
    things(&scene, |at| found(How::Other, "Bilder", at));
    let outcome = scene.does(vec![step()]);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("Didn’t drag"), "{}", outcome.for_ai());
    let scene = Scene::new();
    things(&scene, |_| several(2));
    assert!(scene.does(vec![step()]).for_ai().contains("there are 2 “Arkiv”"));
    assert!(scene.did().is_empty());
    let scene = Scene::new();
    things(&scene, |at| found(How::Name, "Arkiv", (at.0 - 100, at.1)));
    let outcome = scene.does(vec![step()]);
    assert_eq!(scene.did(), ["drag 512,432 to 1436,432"]);
    assert!(outcome.for_ai().contains("from “rapport.docx” to “Arkiv”"), "{}", outcome.for_ai());
}

#[test]
fn a_ring_beside_the_thing_is_told() {
    let ring = || Step { w: Some(40.0), h: Some(40.0), ..Step { action: "circle".into(), ..click("jordglob", 500.0, 500.0) } };
    let scene = Scene::new();
    scene.finds(|_, at, _| found(How::Other, "Språk", at.unwrap()));
    assert!(scene.does(vec![ring()]).for_ai().contains("may be beside the thing"));
    let scene = Scene::new();
    assert_eq!(scene.does(vec![ring()]).for_ai(), "Drew a circle.");
}

// ------------------------------------------------------------ where keys go

#[test]
fn text_waits_for_the_dialog_it_is_for() {
    let scene = Scene::new();
    scene.leads_to(|w, did| {
        if did.starts_with("press ctrl+shift+s") {
            w.after(900, |w| w.bring(window(101, "letter.exe", 0)));
        }
    });
    let outcome = scene.does(vec![press("ctrl+shift+s"), write("rapport"), press("enter")]);
    assert_eq!(scene.did(), ["press ctrl+shift+s in 100", "type rapport", "press enter in 101"], "{}", outcome.for_ai());
    assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "rapport"));

    // The letter had a name already, so it was only saved.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+s") { w.after(100, |w| w.paint(0, [1200, 1300, 300, 60], 90)) });
    let outcome = scene.does(vec![press("ctrl+s"), write("rapport"), press("enter")]);
    assert_eq!(scene.did(), ["press ctrl+s in 100"]);
    assert!(outcome.for_ai().contains("nothing has come up after Ctrl + S"), "{}", outcome.for_ai());

    // A new tab in the same window.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") { w.after(800, |w| w.paint(0, [200, 0, 300, 40], 90)) });
    scene.does(vec![press("ctrl+n"), write("mjölk")]);
    assert_eq!(scene.typed(100), "mjölk");
}

/// Enter in a print dialog prints. In the letter it takes the place of what is marked.
#[test]
fn enter_waits_for_the_dialog_it_is_for() {
    for keys in ["ctrl+p", "ctrl+s"] {
        let scene = Scene::new();
        scene.leads_to(|w, did| if did.starts_with("press ctrl") { w.after(700, |w| w.bring(window(101, "letter.exe", 0))) });
        let outcome = scene.does(vec![press(keys), press("enter")]);
        assert_eq!(scene.did(), [format!("press {keys} in 100"), "press enter in 101".into()], "{}", outcome.for_ai());
        // None comes up, as when the file has a name already.
        let scene = Scene::new();
        let outcome = scene.does(vec![press(keys), press("enter")]);
        assert_eq!(scene.did().len(), 1, "{}", outcome.for_ai());
        assert!(outcome.for_ai().contains("nothing has come up after"), "{}", outcome.for_ai());
    }
}

#[test]
fn text_waits_for_the_box_to_search_in() {
    for keys in ["ctrl+f", "ctrl+h", "ctrl+g", "ctrl+k", "ctrl+t"] {
        let scene = Scene::new();
        scene.leads_to(|w, did| if did.starts_with("press ctrl") { w.after(700, |w| w.bring(window(101, "letter.exe", 0))) });
        let outcome = scene.does(vec![press(keys), write("budget")]);
        assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "budget"), "{keys}: {}", outcome.for_ai());
    }
    // In a Swedish Word it makes the text bold, and the B on the ribbon lights up.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+f") { w.paint(0, [300, 100, 40, 40], 90) });
    let outcome = scene.does(vec![press("ctrl+f"), write("budget"), press("enter")]);
    assert_eq!(scene.typed(100), "", "{}", outcome.for_ai());
    // The box was open already.
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("search", true));
    let outcome = scene.does(vec![press("ctrl+f"), write("budget")]);
    assert_eq!(scene.typed(100), "budget", "{}", outcome.for_ai());
}

/// A button on a tool bar leaves the keyboard in the letter until the new one is up.
#[test]
fn text_after_a_click_waits_for_what_the_click_brings_up() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") {
        w.paint(0, [1240, 50, 80, 40], 90);
        w.after(700, |w| w.bring(window(101, "letter.exe", 0)));
    });
    let outcome = scene.does(vec![click("Nytt brev", 500.0, 50.0), write("rapport")]);
    assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "rapport"), "{}", outcome.for_ai());
    // The one for bold brings up nothing, and then the text belongs in the letter.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") { w.paint(0, [1240, 50, 80, 40], 90) });
    let outcome = scene.does(vec![click("Fet", 500.0, 50.0), write("rapport")]);
    assert_eq!(scene.typed(100), "rapport", "{}", outcome.for_ai());
}

#[test]
fn a_workflow_waits_for_what_its_keys_bring_up() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") { w.after(700, |w| w.bring(window(101, "letter.exe", 0))) });
    let outcome = scene.carries_out(Group::of(Origin::Workflow, vec![press("ctrl+n"), write("mjölk")]));
    assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "mjölk"), "{}", outcome.for_ai());
}

/// A page that draws its own boxes says that it can't be written in.
#[test]
fn the_ai_hears_how_to_write_where_the_page_draws_the_box_itself() {
    for after_the_click in [vec![write("Hej!")], vec![press("ctrl+a"), write("Hej!")]] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some(("page", false));
        let tries = || scene.does([vec![click("Sök", 500.0, 500.0)], after_the_click.clone()].concat()).for_ai();
        // The first time, it has most likely clicked beside the box. Letters are shortcuts then.
        let first = tries();
        assert!(first.contains("click in the right box first") && !first.contains("by itself"), "{first}");
        let second = tries();
        assert!(scene.did().iter().all(|did| did.starts_with("click")) && second.contains("send what comes after the click by itself"), "{second}");
        scene.does(after_the_click);
        assert_eq!(scene.typed(100), "Hej!");
    }
}

/// Files are pasted in a folder, where nothing can be written.
#[test]
fn files_are_pasted_where_nothing_can_be_written() {
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("files", false));
    let began = Instant::now();
    let outcome = scene.does(vec![click("", 500.0, 500.0), press("ctrl+v")]);
    assert_eq!(scene.did().last().map(String::as_str), Some("press ctrl+v in 100"), "{}", outcome.for_ai());
    assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
}

#[test]
fn text_waits_until_something_can_be_written_in() {
    let answers = |after: Option<u64>| {
        let scene = Scene::new();
        scene.leads_to(move |w, did| {
            if did.starts_with("click") {
                w.windows[0].field = Some(("page", false));
                if let Some(after) = after {
                    w.after(after, |w| w.windows[0].field = Some(("answer", true)));
                }
            }
        });
        let outcome = scene.does(vec![click("Svara", 500.0, 500.0), write("Hej!")]);
        (scene.typed(100), outcome.for_ai())
    };
    assert_eq!(answers(Some(900)).0, "Hej!");
    let (typed, heard) = answers(None);
    assert!(typed.is_empty() && heard.contains("nothing that can be written in has the keyboard"), "{heard}");
}

#[test]
fn the_rest_of_the_text_never_ends_up_in_another_window() {
    // A question from another program comes up in the middle of the text.
    let scene = Scene::new();
    scene.pc.world().apps.insert("notepad++".into(), (Duration::from_millis(50), window(300, "notepad++.exe", 0)));
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.paint(0, [200, 0, 300, 40], 90);
        w.after(560, |w| w.bring(window(400, "gup.exe", 0)));
    });
    let outcome = scene.does(vec![with("open", "notepad++"), press("ctrl+n"), write(&LETTER.repeat(3)), press("enter")]);
    // One letter may be on its way already.
    assert!(scene.typed(400).chars().count() <= 1, "{}", scene.typed(400));
    assert!(!scene.typed(300).is_empty(), "{:?}", scene.did());
    assert!(scene.did().iter().all(|did| !did.starts_with("press enter")));
    let heard = outcome.for_ai();
    assert!(heard.contains("The rest isn’t typed") && heard.contains("Another window is in front"), "{heard}");

    // And before the first letter.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.paint(0, [200, 0, 300, 40], 90);
        w.after(60, |w| w.bring(window(400, "gup.exe", 0)));
    });
    scene.does(vec![press("ctrl+n"), write(LETTER), press("enter")]);
    assert_eq!(scene.did(), ["press ctrl+n in 100"]);
}

/// A second after it has started, an app wants to tell about its new version.
#[test]
fn nothing_is_written_in_a_dialog_that_the_ai_hasnt_seen() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("writer".into(), (Duration::from_millis(50), window(300, "writer.exe", 0)));
    scene.pc.world().owners.insert(301, 300);
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.paint(0, [200, 0, 300, 40], 90);
        w.after(560, |w| w.bring(window(301, "writer.exe", 0)));
    });
    let outcome = scene.does(vec![with("open", "writer"), press("ctrl+n"), write(&LETTER.repeat(3)), press("enter")]);
    assert!(!scene.typed(300).is_empty() && scene.typed(301).is_empty(), "{:?}: {}", scene.did(), outcome.for_ai());
    assert!(!scene.did().iter().any(|did| did.starts_with("press enter")), "{:?}", scene.did());

    // The tip of the day, before the first letter.
    for after in [60, 400] {
        let scene = Scene::new();
        scene.pc.world().apps.insert("writer".into(), (Duration::from_millis(50), window(300, "writer.exe", 0)));
        scene.pc.world().owners.insert(301, 300);
        scene.leads_to(move |w, did| if did.starts_with("press ctrl+n") { w.after(after, |w| w.bring(window(301, "writer.exe", 0))) });
        let outcome = scene.does(vec![with("open", "writer"), press("ctrl+n"), write(LETTER), press("enter")]);
        assert!(scene.typed(301).is_empty() && outcome.for_ai().contains("a dialog of the app has come up"), "{after}: {}", outcome.for_ai());
    }

    // One that has come up since the AI got its picture. Enter would answer it.
    let scene = Scene::new();
    let group = scene.group(vec![press("enter")]);
    scene.pc.world().owners.insert(101, 100);
    scene.pc.world().bring(window(101, "letter.exe", 0));
    let outcome = scene.carries_out(group);
    assert!(scene.did().is_empty(), "{:?}: {}", scene.did(), outcome.for_ai());
}

#[test]
fn keys_after_another_screen_wait_for_a_look() {
    let scene = Scene::new();
    let other = Step { action: "switch_screen".into(), screen: Some(2), effect: Some("none".into()), ..Default::default() };
    let outcome = scene.does(vec![other, press("alt+f4")]);
    assert!(scene.did().is_empty() && outcome.screen == 1, "{:?}: {}", scene.did(), outcome.for_ai());
}

/// Glide's own bar is among the windows that Alt+Tab goes between.
#[test]
fn alt_and_tab_never_go_to_glide_itself() {
    let glide = || Window { id: 7, app: "Glide.exe", pid: std::process::id(), screen: 0, field: Some(("prompt", true)) };
    let scene = Scene::new();
    let group = scene.group(vec![press("alt+tab"), press("ctrl+v")]);
    scene.pc.world().bring(glide());
    let outcome = scene.carries_out(group);
    assert_eq!(scene.did().last().map(String::as_str), Some("press ctrl+v in 200"), "{}", outcome.for_ai());
    // “Byt fönster”, written in the bar.
    let scene = Scene::new();
    scene.pc.world().bring(glide());
    scene.desk.window_in_use();
    scene.carries_out(Group::of(Origin::LocalCommand, vec![press("alt+tab")]));
    assert_eq!(scene.pc.active_window(), 200, "{:?}", scene.did());
}

/// It goes to what was used before, and that is no film in a corner. Nor is it the letter,
/// when a box of its own is in front.
#[test]
fn alt_and_tab_go_to_the_app_that_was_used_before() {
    let to = |change: &dyn Fn(&mut World)| {
        let scene = Scene::new();
        change(&mut scene.pc.world());
        scene.does(vec![press("alt+tab"), press("ctrl+v")]);
        scene.did().last().cloned()
    };
    let with_a_film = to(&|w| {
        w.windows.push(window(300, "film.exe", 0));
        w.on_top.push(300);
    });
    assert_eq!(with_a_film.as_deref(), Some("press ctrl+v in 200"));
    let from_a_dialog = to(&|w| {
        w.owners.insert(101, 100);
        w.bring(window(101, "letter.exe", 0));
    });
    assert_eq!(from_a_dialog.as_deref(), Some("press ctrl+v in 200"));
}

#[test]
fn glides_own_shortcut_is_never_pressed() {
    let scene = Scene::new();
    let outcome = scene.does(vec![press("ctrl+space"), press("ctrl+-")]);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("belongs to Glide"), "{:?}: {}", scene.did(), outcome.for_ai());
}

#[test]
fn the_start_menu_and_its_search_are_one() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press meta") { w.bring(window(500, "windows", 0)) });
    // The search takes over when the first letter comes.
    let (pc, began) = (scene.pc.clone(), Instant::now());
    let search = std::thread::spawn(move || while began.elapsed() < Duration::from_secs(4) {
        if pc.world().typed.contains_key(&500) {
            return pc.world().bring(window(501, "windows", 0));
        }
        std::thread::sleep(Duration::from_millis(1));
    });
    scene.does(vec![press("meta"), write("kalkylatorn")]);
    search.join().unwrap();
    assert_eq!(scene.typed(500) + &scene.typed(501), "kalkylatorn");
}

/// The same, and the search takes over at the first letter.
#[test]
fn enter_goes_to_the_search_that_takes_over_on_the_other_screen() {
    let scene = Scene::new();
    {
        let mut w = scene.pc.world();
        w.bring_id(200);
        w.as_it_types = Some(Box::new(|w| w.bring(window(501, "windows", 0))));
    }
    scene.leads_to(|w, did| if did.starts_with("press meta") { w.after(400, |w| w.bring(window(500, "windows", 0))) });
    let steps = vec![press("meta"), write("kalkylatorn"), press("enter")];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(steps) });
    assert_eq!(scene.did().last().map(String::as_str), Some("press enter in 501"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// The AI works on screen 2, and the Start menu comes up on screen 1.
#[test]
fn the_start_menu_may_come_up_on_the_other_screen() {
    let scene = Scene::new();
    scene.pc.world().bring_id(200);
    scene.leads_to(|w, did| if did.starts_with("press meta") { w.bring(window(500, "windows", 0)) });
    let steps = vec![press("meta+s"), write("kalkylatorn"), press("enter")];
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(steps) });
    assert_eq!(scene.typed(500), "kalkylatorn", "{:?} {}", scene.did(), outcome.for_ai());
}

/// The person has gone on working somewhere else while the AI was thinking.
#[test]
fn keys_only_go_to_the_window_the_ai_saw() {
    for steps in [vec![write("mjölk"), press("enter")], vec![press("enter")]] {
        let scene = Scene::new();
        let group = scene.group(steps);
        scene.pc.world().bring_id(200);
        let outcome = scene.carries_out(group);
        assert!(scene.did().is_empty(), "{:?}", scene.did());
        assert!(outcome.for_ai().contains("Another window is in front"), "{}", outcome.for_ai());
        assert_eq!(outcome.screen, 1, "the AI sees where they are now");
    }
}

/// “Stoppa musiken”, when they have gone on somewhere else. Windows takes those keys itself.
#[test]
fn keys_for_sound_work_from_any_window() {
    let scene = Scene::careful();
    let group = scene.group(vec![press("volumedown"), press("playpause")]);
    scene.pc.world().bring_id(200);
    let outcome = scene.carries_out(group);
    assert_eq!(scene.did(), ["press volumedown in 200", "press playpause in 200"], "{}", outcome.for_ai());
    assert!(scene.asked.lock().unwrap().is_empty());

    // Nothing shows when music is paused, and once more would start it again.
    let outcome = Scene::new().does(vec![press("playpause")]);
    assert!(outcome.for_ai().contains("don’t press it again") && !outcome.for_ai().contains("another way"), "{}", outcome.for_ai());

    // They have just written that in Glide's bar, and may go on writing there.
    let scene = Scene::new();
    let group = scene.group(vec![press("volumeup")]);
    scene.desk.last_target.store(100, Ordering::SeqCst);
    scene.pc.world().bring(Window { id: 7, app: "Glide.exe", pid: std::process::id(), screen: 0, field: Some(("prompt", true)) });
    scene.carries_out(group);
    assert_eq!(scene.did(), ["press volumeup in 7"]);

    // But what runs as administrator lets nothing through.
    let scene = Scene::new();
    scene.pc.world().windows = vec![window(300, "admin.exe", 0), window(100, "letter.exe", 0)];
    let outcome = scene.does(vec![press("playpause")]);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("administrator"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// A click brings up a window on the other screen, and the AI hasn't seen it. The volume is
/// turned down all the same, but nothing is written there.
#[test]
fn a_key_for_sound_hides_no_window_on_the_other_screen() {
    for (steps, did) in [
        (vec![click("Svara", 500.0, 500.0), write("hej"), press("enter")], 1),
        (vec![click("Svara", 500.0, 500.0), press("volumedown"), write("hej"), press("enter")], 2),
    ] {
        let scene = Scene::new();
        scene.leads_to(|w, did| if did.starts_with("click") { w.after(60, |w| w.bring(window(300, "letter.exe", 1))) });
        let outcome = scene.does(steps);
        assert!(scene.typed(300).is_empty() && scene.did().len() == did, "{:?} {}", scene.did(), outcome.for_ai());
        assert!(outcome.screen == 1 && outcome.for_ai().contains("on screen 2 now"), "{}", outcome.for_ai());
    }
}

/// “Höj volymen … nej, vänta”. It waits for what they say, as any other step.
#[test]
fn a_key_for_sound_waits_while_someone_talks() {
    let scene = Scene::new();
    let group = scene.group(vec![press("volumeup")]);
    scene.desk.person.voice.begins(Instant::now());
    let over = group.over.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        over.store(true, Ordering::SeqCst);
    });
    let outcome = scene.carries_out(group);
    assert!(scene.did().is_empty() && outcome.new_words, "{:?}", scene.did());
}

/// They change nothing about where the text goes. The keyboard gets to the box a little after the
/// click on it.
#[test]
fn text_waits_for_its_box_also_after_a_key_for_sound() {
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("page", false));
    scene.leads_to(|w, did| if did.starts_with("click") { w.after(900, |w| w.windows[0].field = Some(("name", true))) });
    let went_to = Arc::new(Mutex::new(None));
    let field = went_to.clone();
    scene.pc.world().as_it_types = Some(Box::new(move |w| *field.lock().unwrap() = w.windows[0].field));
    let outcome = scene.does(vec![click("Namn", 500.0, 500.0), press("mute"), write("Karin")]);
    assert_eq!(scene.did()[1..], ["press mute in 100", "type Karin"], "{}", outcome.for_ai());
    assert_eq!(*went_to.lock().unwrap(), Some(("name", true)));
}

/// The keyboard is in a box with one line: a search box, an address bar or what is written to
/// someone in a chat. What the keys ask for takes a second and a half to come up.
#[test]
fn text_waits_for_a_dialog_also_when_the_keyboard_is_in_a_search_box() {
    // In a chat, the box may be the one for messages.
    for (app, keys) in [("letter.exe", "ctrl+s"), ("letter.exe", "ctrl+n"), ("slack.exe", "ctrl+k"), ("slack.exe", "ctrl+f")] {
        let scene = Scene::new();
        scene.pc.world().windows[0] = Window { field: Some(("search", true)), ..window(100, app, 0) };
        scene.leads_to(move |w, did| if did.starts_with(&format!("press {keys}")) { w.after(1500, move |w| w.bring(window(101, app, 0))) });
        let outcome = scene.does(vec![press(keys), write("rapport"), press("enter")]);
        assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "rapport"), "{keys}: {:?} {}", scene.did(), outcome.for_ai());
    }
    // Nothing comes up. Then only keys that are for searching may be about the box that is there.
    for (keys, typed) in [("ctrl+s", ""), ("ctrl+n", ""), ("ctrl+f", "rapport")] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some(("search", true));
        let outcome = scene.does(vec![press(keys), write("rapport")]);
        assert_eq!(scene.typed(100), typed, "{keys}: {}", outcome.for_ai());
    }
}

/// The click is in another window than the one in front, and the dialog that it leads to takes
/// a while.
#[test]
fn text_waits_for_what_a_button_in_another_window_brings_up() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") {
        w.bring_id(200);
        w.after(600, |w| w.bring(window(201, "chat.exe", 1)));
    });
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![click("Infoga länk", 500.0, 50.0), write("svt.se")]) });
    assert_eq!((scene.typed(200).as_str(), scene.typed(201).as_str()), ("", "svt.se"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// “Arkiv, Spara som” and a file name. The letter gets the keyboard back from the menu at once,
/// and the dialog comes up a moment later. Some menus never have the keyboard.
#[test]
fn the_name_of_a_file_waits_for_the_dialog_that_a_menu_brings_up() {
    for (has_the_keyboard, item, takes) in [(true, "Spara som", 700), (false, "Spara som", 700), (false, "Spara som…", 1500)] {
        let scene = Scene::new();
        if has_the_keyboard {
            scene.pc.world().windows[0].field = Some(("menu", false));
        }
        scene.finds(move |words, at, _| {
            let mut answer = found(How::Name, words, at.unwrap());
            if let Some(thing) = answer.found.as_mut() {
                thing.menu = !has_the_keyboard;
            }
            answer
        });
        scene.leads_to(move |w, did| if did.starts_with("click") {
            w.windows[0].field = Some(("text", true));
            w.paint(0, [20, 60, 400, 600], 90);
            w.after(takes, |w| w.bring(Window { field: Some(("file name", true)), ..window(101, "letter.exe", 0) }));
        });
        let outcome = scene.does(vec![click(item, 200.0, 200.0), write("rapport"), press("enter")]);
        assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "rapport"), "{item}: {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// Many menus are windows of their own, and some apps don't say that it's a menu. The dialog may
/// take a while, or never come.
#[test]
fn a_menu_that_is_gone_after_the_click_was_a_menu() {
    for (item, takes, dialog) in [("Spara som", 900, "rapport"), ("Spara som…", 1700, "rapport"), ("Spara som…", 9000, "")] {
        let scene = Scene::new();
        {
            let mut w = scene.pc.world();
            w.windows.insert(0, Window { field: None, ..window(150, "letter.exe", 0) });
            w.menus = vec![150];
        }
        scene.leads_to(move |w, did| if did.starts_with("click") {
            w.windows.retain(|w| w.id != 150);
            w.paint(0, [20, 60, 700, 600], 90);
            w.after(takes, |w| w.bring(Window { field: Some(("file name", true)), ..window(101, "letter.exe", 0) }));
        });
        let outcome = scene.does(vec![click(item, 150.0, 200.0), write("rapport"), press("enter")]);
        assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", dialog), "{item}, {takes} ms: {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// Some apps draw everything themselves, and tell Windows nothing about their boxes. The row to
/// search in can be seen all the same.
#[test]
fn text_goes_in_a_box_that_the_app_tells_nothing_about() {
    let scene = Scene::new();
    scene.pc.world().windows[0].field = None;
    scene.leads_to(|w, did| if did.starts_with("press ctrl+f") { w.after(200, |w| w.paint(0, [0, 1200, 2560, 60], 90)) });
    let outcome = scene.does(vec![press("ctrl+f"), write("faktura"), press("enter")]);
    assert_eq!(scene.typed(100), "faktura", "{}", outcome.for_ai());
    assert_eq!(scene.did().last().map(String::as_str), Some("press enter in 100"));
}

/// The same app only says “Saved” at the bottom, since the file has a name already, or it says
/// so and brings up a dialog later. The name of a file is never for the file itself.
#[test]
fn a_change_somewhere_else_is_no_dialog() {
    for dialog in [false, true] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = None;
        scene.leads_to(move |w, did| if did.starts_with("press ctrl+s") {
            w.after(60, |w| w.paint(0, [20, 1400, 400, 24], 90));
            if dialog {
                w.after(900, |w| w.bring(window(101, "letter.exe", 0)));
            }
        });
        let outcome = scene.does(vec![press("ctrl+s"), write("rapport"), press("enter")]);
        assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", if dialog { "rapport" } else { "" }), "{:?} {}", scene.did(), outcome.for_ai());
    }
}

/// The box to search in is open already. Someone who searches again doesn't wait long. In a
/// chat, that box may be the one for messages.
#[test]
fn a_box_to_search_in_that_is_open_is_used_soon() {
    for (app, typed) in [("letter.exe", ("budget", "")), ("slack.exe", ("", "budget"))] {
        let scene = Scene::new();
        scene.pc.world().windows[0] = Window { field: Some(("search", true)), ..window(100, app, 0) };
        scene.leads_to(move |w, did| if did.starts_with("press ctrl+k") { w.after(1500, move |w| w.bring(window(101, app, 0))) });
        let outcome = scene.does(vec![press("ctrl+k"), write("budget")]);
        assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), typed, "{app}: {}", outcome.for_ai());
    }
}

/// “Ändra rubriken till Budget”, on a page that draws its boxes itself and tells nobody.
#[test]
fn the_ai_hears_how_to_write_over_something_there_too() {
    let scene = Scene::new();
    scene.pc.world().windows[0].field = Some(("page", false));
    let tries = || scene.does(vec![click("Rubrik", 500.0, 500.0), press("ctrl+a"), write("Budget")]).for_ai();
    let heard = [tries(), tries()];
    assert!(heard[1].contains("send what comes after the click by itself"), "it's never told how: {heard:#?}");
}

/// Ctrl+N in an app that was just opened makes a window of its own, on the screen where the last
/// one was. The text is for that one.
#[test]
fn a_new_document_on_the_other_screen_gets_its_text() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_millis(300), window(300, "word.exe", 0)));
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.after(200, |w| {
            w.paint(1, [0, 0, 1920, 1080], 60);
            w.bring(window(301, "word.exe", 1));
        });
    });
    let outcome = scene.does(vec![with("open", "word"), press("ctrl+n"), write(LETTER)]);
    assert_eq!(scene.typed(301), LETTER, "{:?} {}", scene.did(), outcome.for_ai());
}

/// A click in the box for messages, in a chat that isn't in front.
#[test]
fn a_click_in_a_chat_on_the_other_screen_writes_there() {
    let scene = Scene::new();
    scene.pc.world().windows = vec![window(100, "letter.exe", 0), window(200, "chat.exe", 1)];
    let group = scene.group(vec![click("Meddelande", 500.0, 500.0), write("Hej!")]);
    let outcome = scene.carries_out(Group { seen: Some(scene.seen(1)), ..group });
    assert_eq!(scene.typed(200), "Hej!", "{:?} {}", scene.did(), outcome.for_ai());
}

/// Some letters may end with a new line, to make room for the next one. In a box with one line
/// on a page, that may send the form.
#[test]
fn a_new_line_at_the_end_never_sends_a_form() {
    for (field, page, typed) in [("search", true, "Hej"), ("letter", true, "Hej\n"), ("search", false, "Hej\n")] {
        let scene = Scene::new();
        scene.pc.world().windows[0].field = Some((field, true));
        scene.pc.world().pages = if page { vec![100] } else { vec![] };
        let outcome = scene.does(vec![write("Hej\n")]);
        assert_eq!(scene.typed(100), typed, "{field}, on a page: {page}");
        assert_eq!(outcome.for_ai().contains("not the new line at the end"), typed == "Hej", "{}", outcome.for_ai());
    }
}

/// Two boxes of the same app are open beside the sheet, and one of them has the keyboard.
#[test]
fn alt_and_tab_go_past_all_that_belongs_to_the_app() {
    let scene = Scene::new();
    {
        let mut w = scene.pc.world();
        w.windows = vec![window(101, "excel.exe", 0), window(102, "excel.exe", 0), window(100, "excel.exe", 0), window(200, "letter.exe", 0)];
        w.owners.insert(101, 100);
        w.owners.insert(102, 100);
    }
    let outcome = scene.does(vec![press("ctrl+c"), press("alt+tab"), press("ctrl+v")]);
    assert_eq!(scene.did().last().map(String::as_str), Some("press ctrl+v in 200"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// “Sök och ersätt” is open beside the sheet, as it stays in Excel and Word. It belongs to the
/// sheet, so Alt+Tab goes past it.
#[test]
fn alt_and_tab_go_past_a_dialog_of_the_app_in_front() {
    let scene = Scene::new();
    {
        let mut w = scene.pc.world();
        w.windows = vec![window(100, "excel.exe", 0), window(101, "excel.exe", 0), window(200, "letter.exe", 0)];
        w.owners.insert(101, 100);
    }
    // That is where Windows itself goes.
    scene.leads_to(|w, did| if did.starts_with("press alt+tab") { w.bring_id(200) });
    let outcome = scene.does(vec![press("ctrl+c"), press("alt+tab"), press("ctrl+v")]);
    assert_eq!(scene.did().last().map(String::as_str), Some("press ctrl+v in 200"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// Ctrl+K and then S saves all files in VS Code. Nothing comes up in between.
#[test]
fn a_shortcut_in_two_parts_is_pressed() {
    for second in ["s", "v", "z"] {
        let scene = Scene::new();
        scene.pc.world().windows[0].app = "Code.exe";
        let outcome = scene.does(vec![press("ctrl+k"), press(second)]);
        assert_eq!(scene.did().last(), Some(&format!("press {second} in 100")), "{}", outcome.for_ai());
    }
}

/// “Kopiera allt och klistra in det i ett nytt dokument.”
#[test]
fn what_is_pasted_waits_for_the_new_document() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") { w.after(700, |w| w.bring(window(101, "letter.exe", 0))) });
    let outcome = scene.does(vec![press("ctrl+a"), press("ctrl+c"), press("ctrl+n"), press("ctrl+v")]);
    assert_eq!(scene.did().last().map(String::as_str), Some("press ctrl+v in 101"), "{:?} {}", scene.did(), outcome.for_ai());
}

/// What the clipboard held each time something was pasted, as `World::copies` counts it. It's 1 for what
/// was there from the start.
fn pasted(scene: &Scene, mut leads_to: impl FnMut(&mut World, &str) + Send + 'static) -> Arc<Mutex<Vec<u32>>> {
    let pasted = Arc::new(Mutex::new(Vec::new()));
    let notes = pasted.clone();
    scene.leads_to(move |w, did| {
        if did.starts_with("press ctrl+v") {
            notes.lock().unwrap().push(w.copies);
        }
        leads_to(w, did);
    });
    pasted
}

/// “Kopiera numret till mejlet.” Nothing is marked, and an old password may still be in the clipboard.
#[test]
fn what_was_copied_before_is_never_pasted_instead() {
    let heard = |app: &'static str, copying: Option<u64>, steps: &[&str]| {
        let scene = Scene::new();
        scene.pc.world().windows[0].app = app;
        scene.pc.world().copying = copying;
        let pasted = pasted(&scene, |_, _| {});
        let told = scene.does(steps.iter().map(|keys| press(keys)).collect()).for_ai();
        let pasted = pasted.lock().unwrap().clone();
        (scene.did().len(), pasted, told)
    };
    for keys in ["ctrl+c", "ctrl+x"] {
        let (did, _, told) = heard("letter.exe", None, &[keys, "alt+tab", "ctrl+v"]);
        assert!(did == 1 && told.contains("Nothing has been copied") && told.contains("2 step(s) weren’t done"), "{did} {told}");
        // A slow app is waited for.
        let (_, pasted, told) = heard("letter.exe", Some(700), &[keys, "alt+tab", "ctrl+v"]);
        assert!(pasted == [2] && told.contains("It was copied"), "{pasted:?} {told}");
    }
    // Also when nothing is pasted yet. A late one is never taken for the next one.
    let (_, _, told) = heard("letter.exe", Some(700), &["ctrl+c"]);
    assert!(told.contains("It was copied"), "{told}");
    let (_, pasted, told) = heard("letter.exe", Some(600), &["ctrl+c", "tab", "ctrl+c", "alt+tab", "ctrl+v"]);
    assert_eq!(pasted, [3], "{told}");
    let (_, pasted, told) = heard("letter.exe", Some(1300), &["ctrl+c", "tab", "ctrl+c", "alt+tab", "ctrl+v"]);
    assert!(pasted.is_empty(), "{pasted:?} {told}");
    // Nothing is pasted, or it's a picture that has been copied by then.
    let (did, _, told) = heard("letter.exe", None, &["ctrl+c", "escape"]);
    assert!(did == 2 && told.contains("Nothing has been copied"), "{told}");
    let scene = Scene::new();
    scene.pc.world().copying = None;
    let picture = Step { action: "copy_region".into(), x: Some(0.0), y: Some(0.0), w: Some(500.0), h: Some(500.0), ..Default::default() };
    let told = scene.does(vec![press("ctrl+c"), picture, press("alt+tab"), press("ctrl+v")]).for_ai();
    assert_eq!(scene.did().last().map(String::as_str), Some("press ctrl+v in 200"), "{told}");
    // What is copied on another PC needs a moment to come here. In that window it can be pasted anyway.
    let (_, pasted, told) = heard("mstsc.exe", Some(1200), &["ctrl+c", "alt+tab", "ctrl+v"]);
    assert!(pasted == [2] && told.contains("It was copied"), "{pasted:?} {told}");
    let (did, _, told) = heard("mstsc.exe", None, &["ctrl+c", "alt+tab", "ctrl+v"]);
    assert!(did == 1 && told.contains("Nothing has been copied"), "{told}");
    let (did, _, told) = heard("mstsc.exe", None, &["ctrl+c", "end", "ctrl+v"]);
    assert!(did == 3 && !told.contains("copied"), "{told}");
    // Someone says something else before anyone knows. The text may have been cut out all the same.
    let scene = Scene::new();
    scene.pc.world().copying = None;
    let group = scene.group(vec![press("ctrl+x"), press("alt+tab"), press("ctrl+v")]);
    let over = group.over.clone();
    scene.leads_to(move |_, _| over.store(true, Ordering::SeqCst));
    let told = scene.carries_out(group).for_ai();
    assert!(told.starts_with("Pressed Ctrl + X. The person said something new"), "{told}");
    // Windows doesn't tell, so nobody knows.
    let scene = Scene::new();
    scene.pc.world().copies = 0;
    scene.pc.world().copying = None;
    let told = scene.does(vec![press("ctrl+c"), press("alt+tab"), press("ctrl+v")]).for_ai();
    assert!(scene.did().len() == 3 && !told.contains("copied"), "{told}");
}

/// Blender keeps what it copies to itself. The AI gets to know how to go on when it sees that.
#[test]
fn a_program_with_a_clipboard_of_its_own_can_still_be_used() {
    let scene = Scene::new();
    scene.pc.world().copying = None;
    let told = scene.does(vec![press("ctrl+c"), press("ctrl+v")]).for_ai();
    assert!(scene.did().len() == 1 && told.contains("send the paste by itself"), "{told}");
    assert_eq!(scene.does(vec![press("ctrl+v")]).done.len(), 1);
    // Someone has saved these steps in a workflow, and knows what they do there.
    let group = Group { origin: Origin::Workflow, ..scene.group(vec![press("ctrl+c"), press("ctrl+v")]) };
    assert_eq!(scene.carries_out(group).done.len(), 2);
}

/// In a terminal those keys end what is running, when nothing is marked. “Avsluta det och klistra in
/// kommandot som jag kopierade.” And in Git Bash, marking something copies it.
#[test]
fn keys_that_copy_may_be_for_something_else_in_a_terminal() {
    for (steps, all) in [
        (["ctrl+c", "up"].map(press).to_vec(), true),
        (["ctrl+c", "ctrl+c", "ctrl+v", "enter"].map(press).to_vec(), true),
        (["ctrl+c", "alt+tab", "ctrl+v"].map(press).to_vec(), false),
    ] {
        let scene = Scene::new();
        scene.pc.world().windows[0].app = "WindowsTerminal.exe";
        scene.pc.world().copying = None;
        let (count, told) = (steps.len(), scene.does(steps).for_ai());
        assert!((scene.did().len() == count) == all && told.contains("copied") != all, "{:?} {told}", scene.did());
    }
    // “Kopiera som sökväg” in File Explorer. In a browser those keys bring up something for those who make pages.
    for (app, copies) in [("explorer.exe", true), ("WindowsTerminal.exe", true), ("browser.exe", false)] {
        let scene = Scene::new();
        scene.pc.world().windows[0].app = app;
        scene.pc.world().copying = None;
        let told = scene.does(["ctrl+shift+c", "alt+tab", "ctrl+v"].map(press).to_vec()).for_ai();
        assert_eq!(scene.did().len() == 1, copies, "{app}: {:?} {told}", scene.did());
    }
    let scene = Scene::new();
    scene.pc.world().windows[0].app = "mintty.exe";
    scene.pc.world().copying = None;
    let pasted = pasted(&scene, |w, did| if did.starts_with("drag") { w.copies += 1 });
    let mark = Step { target: None, to_target: None, ..drag(("", 200.0, 500.0), ("", 600.0, 500.0)) };
    let told = scene.does(vec![mark.clone(), press("ctrl+c"), press("alt+tab"), press("ctrl+v")]).for_ai();
    assert_eq!(*pasted.lock().unwrap(), [2], "{told}");
    // An AI that looks at what it has marked first has to know that it's copied by then.
    scene.pc.world().bring_id(100);
    let told = scene.does(vec![mark]).for_ai();
    assert!(told.contains("It was copied"), "{told}");
    // These keys never end what is running, so they are for copying.
    let scene = Scene::new();
    scene.pc.world().windows[0].app = "WindowsTerminal.exe";
    scene.pc.world().copying = None;
    let told = scene.does(vec![press("ctrl+shift+c"), write("cd "), press("ctrl+shift+v"), press("enter")]).for_ai();
    assert!(scene.did().len() == 1 && told.contains("Nothing has been copied"), "{:?} {told}", scene.did());
}

/// “Kopiera länken till mejlet.” The site needs a second to make one.
#[test]
fn a_button_may_copy_something() {
    let steps = |words: &str| vec![click(words, 500.0, 500.0), press("alt+tab"), press("ctrl+v")];
    for (takes, words, is) in [
        (Some(1200), "Kopiera länk", vec![2]),
        (Some(1200), "Copy", vec![2]),
        (None, "Copy link", vec![]),
        // Nobody knows what this one does.
        (None, "Copyright", vec![1]),
    ] {
        let scene = Scene::new();
        let pasted = pasted(&scene, move |w, did| if let Some(ms) = takes.filter(|_| did.starts_with("click")) { w.after(ms, |w| w.copies += 1) });
        let told = scene.does(steps(words)).for_ai();
        assert_eq!(*pasted.lock().unwrap(), is, "{words}: {told}");
    }
    // Nothing shows on the screen, and an AI that hears that would click once more.
    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(300, |w| w.copies += 1));
    let told = scene.does(vec![click("Copy", 500.0, 500.0)]).for_ai();
    assert!(told.contains("It was copied") && !told.contains("Nothing on the screen"), "{told}");
    // It may also be pasted with a menu.
    let scene = Scene::new();
    scene.pc.world().copying = None;
    let right_click = Step { action: "right_click".into(), ..click("Belopp", 300.0, 300.0) };
    let told = scene.does(vec![press("ctrl+c"), right_click, click("Klistra in", 500.0, 500.0)]).for_ai();
    assert_eq!(scene.did(), ["press ctrl+c in 100"], "{told}");
}

/// The site never makes a link. The box to write in can only be found when the mail is in front, so without Allow
/// everything the paste has to wait for the next call. An AI that only hears that some steps are left does those.
#[test]
fn a_link_that_wasnt_copied_is_told_about_also_when_the_paste_has_to_wait() {
    for scene in [Scene::new(), Scene::careful()] {
        scene.pc.world().windows[1].screen = 0;
        let pc = scene.pc.clone();
        scene.finds(move |words, at, _| match words {
            "Meddelande" if pc.active_window() == 100 => nothing(),
            _ => at.map_or_else(nothing, |at| found(How::Name, words, at)),
        });
        let pasted = pasted(&scene, |_, _| {});
        let outcome = scene.does(vec![click("Kopiera länk", 500.0, 500.0), press("alt+tab"), click("Meddelande", 300.0, 300.0), press("ctrl+v")]);
        assert!(pasted.lock().unwrap().is_empty() && outcome.for_ai().contains("Nothing has been copied"), "{}: {}", scene.cfg.allow_all, outcome.for_ai());
        assert_eq!(outcome.copied, Some((false, 1)));
        // Nobody can be sure that it was to copy something when nothing is pasted.
        let outcome = scene.does(vec![click("Kopiera länk", 500.0, 500.0)]);
        assert!(outcome.for_ai().contains("Nothing has come into the clipboard so far") && outcome.for_ai().contains("Nothing on the screen changed"), "{}", outcome.for_ai());
        assert_eq!(outcome.copied, Some((false, 1)));
    }
}

/// “Stoppa servern, gå till mappen app och kör det som jag kopierade.” All of it is in one terminal. And on another PC, what
/// is copied may stay there, and is pasted in another box there.
#[test]
fn what_was_copied_may_be_for_the_same_window() {
    let terminal = vec![press("ctrl+c"), write("cd app"), press("enter"), press("ctrl+v"), press("enter")];
    let search = || click("Sök", 300.0, 300.0);
    for (app, steps) in [
        ("WindowsTerminal.exe", terminal),
        ("vmconnect.exe", vec![press("ctrl+c"), search(), press("ctrl+v")]),
        ("vmconnect.exe", vec![click("Kopiera", 500.0, 500.0), search(), press("ctrl+v")]),
    ] {
        let scene = Scene::new();
        scene.pc.world().windows[0].app = app;
        scene.pc.world().copying = None;
        let (count, outcome) = (steps.len(), scene.does(steps));
        assert_eq!(scene.did().len(), count, "{app}: {:?} {}", scene.did(), outcome.for_ai());
    }
    // The box is in another window.
    let scene = Scene::new();
    scene.pc.world().windows[0].app = "vmconnect.exe";
    scene.pc.world().copying = None;
    let outcome = scene.does(vec![press("ctrl+c"), on(2, click("Meddelande", 500.0, 500.0)), press("ctrl+v")]);
    assert_eq!(scene.did(), ["press ctrl+c in 100"], "{}", outcome.for_ai());
}

/// The person has copied something, and wants it in the sheet that is called “Copy of Budget”.
#[test]
fn a_name_that_begins_with_copy_copies_nothing() {
    let scene = Scene::new();
    let pasted = pasted(&scene, |_, _| {});
    let heard = scene.does(vec![click("Copy of Budget", 500.0, 100.0), press("ctrl+v")]).for_ai();
    assert!(*pasted.lock().unwrap() == [1] && !heard.contains("clipboard"), "{heard}");
}

/// The link was copied with the button. Then the AI presses the keys, too, and nothing is marked.
#[test]
fn what_is_said_about_the_clipboard_is_never_the_opposite() {
    let scene = Scene::new();
    scene.pc.world().copying = None;
    let pasted = pasted(&scene, |w, did| if did.starts_with("click") { w.copies += 1 });
    let steps = vec![click("Kopiera länk", 500.0, 500.0), press("ctrl+c")];
    let heard = scene.does(steps.clone()).for_ai();
    assert!(heard.contains("It was copied") && !heard.contains("Nothing has been copied"), "{heard}");
    let heard = scene.does([steps, vec![press("alt+tab"), press("ctrl+v")]].concat()).for_ai();
    assert_eq!(*pasted.lock().unwrap(), [3], "{heard}");
}

/// A copy shows nothing on the screen, so nobody waits for that. And an AI that hears that nothing
/// changed would try another way.
#[test]
fn a_copy_that_worked_is_told_about() {
    let scene = Scene::new();
    let began = Instant::now();
    let told = scene.does(vec![press("ctrl+c")]).for_ai();
    let took = began.elapsed();
    assert!(told.contains("It was copied") && !told.contains("Nothing"), "{told}");
    assert!(took < Duration::from_millis(850), "{took:?}");
    // What comes after it may well have led to nothing.
    let told = scene.does(vec![press("ctrl+c"), click("Skicka", 500.0, 500.0)]).for_ai();
    assert!(told.contains("Nothing on the screen changed"), "{told}");
}

/// “Flytta stycket till slutet.” What was below it moves up a moment after the keys, and then another line
/// is where the AI points. It gets to see that, also when the app is slow.
#[test]
fn what_is_cut_out_leaves_a_gap_that_closes() {
    for takes in [80, 250] {
        let scene = Scene::new();
        scene.pc.world().paint(0, [1100, 700, 400, 40], 60);
        scene.leads_to(move |w, did| if did.starts_with("press ctrl+x") { w.after(takes, |w| w.paint(0, [1100, 650, 400, 90], 140)) });
        let outcome = scene.does(vec![press("ctrl+x"), click("", 500.0, 500.0), press("ctrl+v")]);
        assert_eq!(scene.did(), ["press ctrl+x in 100"], "{}", outcome.for_ai());
    }
    let scene = Scene::new();
    scene.leads_to(|w, _| w.after(600, |w| w.paint(0, [200, 200, 1500, 900], 60)));
    let outcome = scene.does(vec![press("ctrl+x")]);
    assert_eq!(outcome.effect, Some(Effect::Something), "{}", outcome.for_ai());
}

/// “Spara och visa förhandsvisningen.” In an editor those keys don't paste anything.
#[test]
fn keys_that_paste_may_show_something_in_an_editor() {
    for (app, both) in [("Code.exe", true), ("letter.exe", false)] {
        let scene = Scene::new();
        scene.pc.world().windows[0].app = app;
        let outcome = scene.does(vec![press("ctrl+s"), press("ctrl+shift+v")]);
        assert_eq!(scene.did().len() == 2, both, "{app}: {:?} {}", scene.did(), outcome.for_ai());
    }
}

/// “Ändra rubriken till Budget.” The box comes up half a second after the click, and an AI
/// marks what is in it before it writes.
#[test]
fn what_is_marked_before_text_is_in_the_box_that_was_clicked() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") {
        w.paint(0, [1240, 50, 80, 40], 90);
        w.after(700, |w| w.bring(window(101, "letter.exe", 0)));
    });
    let outcome = scene.does(vec![click("Byt namn", 500.0, 50.0), press("ctrl+a"), write("Budget")]);
    assert_eq!((scene.typed(100).as_str(), scene.typed(101).as_str()), ("", "Budget"), "{:?} {}", scene.did(), outcome.for_ai());
}

// ------------------------------------------------------------ the person goes first

#[test]
fn a_cough_doesnt_bring_back_the_old_window() {
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.after(300, |w| w.bring(window(101, "letter.exe", 0)));
    });
    let voice = scene.desk.person.clone();
    let (pc, began) = (scene.pc.clone(), Instant::now());
    let cough = std::thread::spawn(move || while began.elapsed() < Duration::from_secs(5) {
        if pc.world().typed.get(&101).is_some_and(|text| text.len() > 20) {
            voice.voice.begins(Instant::now());
            std::thread::sleep(Duration::from_millis(300));
            return voice.voice.ends(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(2));
    });
    let outcome = scene.does(vec![press("ctrl+n"), write(LETTER)]);
    cough.join().unwrap();
    assert_eq!(scene.typed(101), LETTER, "{}", outcome.for_ai());
    assert!(scene.did().iter().all(|did| !did.starts_with("forward")), "{:?}", scene.did());
}

#[test]
fn someone_who_clicks_elsewhere_ends_it_before_the_next_key() {
    // While Glide waits for the screen after a click.
    let scene = Scene::new();
    scene.leads_to(|w, did| if did.starts_with("click") {
        w.after(100, |w| {
            w.person_presses();
            w.bring_id(200);
        });
    });
    let outcome = scene.does(vec![click("Namn", 300.0, 300.0), press("ctrl+a"), write("hej")]);
    assert_eq!(scene.did(), ["click 768,432"]);
    assert!(outcome.for_ai().contains("The person used the mouse"), "{}", outcome.for_ai());

    // They begin to say something at the same moment.
    let scene = Scene::new();
    let person = scene.desk.person.clone();
    scene.leads_to(move |w, did| if did.starts_with("click") {
        let person = person.clone();
        w.after(100, move |_| person.voice.begins(Instant::now()));
    });
    let began = Instant::now();
    let over = scene.group(vec![click("Skicka", 300.0, 300.0), press("enter")]);
    let ends = over.over.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1400));
        ends.store(true, Ordering::SeqCst);
    });
    let outcome = scene.carries_out(over);
    assert_eq!(scene.did(), ["click 768,432"], "“nej, vänta”");
    assert!(outcome.new_words && began.elapsed() < Duration::from_secs(3));
}

/// The app takes its time to say what has the keyboard, and meanwhile the person acts.
#[test]
fn nothing_is_pressed_after_stop_or_in_the_persons_own_window() {
    for stops in [true, false] {
        let scene = Scene::new();
        let group = scene.group(vec![press("ctrl+s")]);
        let cancel = scene.desk.cancel.clone();
        scene.pc.world().meanwhile = Some(Box::new(move |w| {
            if stops {
                cancel.store(true, Ordering::SeqCst);
            } else {
                w.person_presses();
                w.bring_id(200);
            }
        }));
        let _ = scene.desk.carry_out(&scene.cfg, &group);
        assert!(scene.did().is_empty() && scene.pc.world().meanwhile.is_none(), "stops: {stops} {:?}", scene.did());
    }
}

/// Windows believes that a key is down, as it may after a remote desktop.
#[test]
fn text_doesnt_wait_for_ever_for_a_key_that_is_stuck() {
    let scene = Scene::new();
    scene.pc.world().holds = true;
    let group = scene.group(vec![write("Hej!")]);
    let outcome = scene.desk.carry_out(&scene.cfg, &group).unwrap();
    assert!(outcome.failed && outcome.for_ai().contains("is held down"), "{}", outcome.for_ai());
}

#[test]
fn someone_who_is_writing_somewhere_is_left_alone() {
    let scene = Scene::new();
    let group = scene.group(vec![press("enter")]);
    scene.pc.world().person_presses();
    let outcome = scene.carries_out(group);
    assert!(scene.did().is_empty() && outcome.for_ai().contains("The person used the mouse"), "{}", outcome.for_ai());
}

/// They answer a chat while the app that they asked for is loading.
#[test]
fn someone_who_works_elsewhere_while_an_app_starts_is_left_alone() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_millis(900), window(300, "word.exe", 0)));
    scene.leads_to(|w, did| match did {
        "open word" => w.after(300, |w| {
            w.person_presses();
            w.bring_id(200);
        }),
        _ => w.paint(0, [200, 0, 300, 40], 90),
    });
    let outcome = scene.does(vec![with("open", "word"), press("ctrl+n"), write(LETTER)]);
    assert_eq!(scene.did(), ["open word"], "{}", outcome.for_ai());
    assert!(outcome.for_ai().contains("The person used the mouse"), "{}", outcome.for_ai());
}

/// They click in Glide's own bar while an app that the AI opens is loading, and write nothing.
/// That is no other app, so the steps go on.
#[test]
fn a_click_in_glides_own_bar_while_an_app_starts_ends_nothing() {
    let scene = Scene::new();
    scene.pc.world().apps.insert("word".into(), (Duration::from_millis(900), window(300, "word.exe", 0)));
    scene.leads_to(|w, did| match did {
        "open word" => w.after(200, |w| {
            w.bring(Window { id: 9, app: "Glide.exe", pid: std::process::id(), screen: 0, field: None });
            w.person_presses();
        }),
        _ => w.paint(0, [200, 0, 300, 40], 90),
    });
    let outcome = scene.does(vec![with("open", "word"), press("ctrl+n"), write(LETTER)]);
    assert_eq!(scene.typed(300), LETTER, "{}", outcome.for_ai());
}

#[test]
fn a_key_that_is_held_down_only_makes_glide_wait() {
    let scene = Scene::new();
    // Ctrl, on its way to Ctrl and space.
    scene.pc.world().as_it_types = Some(Box::new(|w| {
        w.holds = true;
        w.after(500, |w| w.holds = false);
    }));
    let outcome = scene.does(vec![write(LETTER)]);
    assert_eq!(scene.typed(100), LETTER, "{}", outcome.for_ai());
    assert!(scene.did().len() >= 2, "it waited in the middle: {:?}", scene.did());
}

// ------------------------------------------------------------ asking first

/// A letter is in use on screen 1, and the AI has gone to screen 2, where it sees a chat or a
/// terminal. Whatever gets the keys has to be what they were judged for.
#[test]
fn nothing_is_sent_or_run_on_the_ais_screen_without_a_question() {
    let mut without = Vec::new();
    for (app, step) in [("ms-teams.exe", press("enter")), ("WindowsTerminal.exe", press("enter")), ("WindowsTerminal.exe", write("shutdown /s\n"))] {
        let scene = Scene::careful();
        scene.pc.world().windows = vec![window(100, "letter.exe", 0), window(200, app, 1)];
        scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![step]) });
        let got_it = !scene.typed(200).is_empty() || scene.did().iter().any(|did| did.ends_with("in 200"));
        if got_it && scene.asked.lock().unwrap().is_empty() {
            without.push(format!("{app}: {:?}", scene.did()));
        }
    }
    assert!(without.is_empty(), "nobody was asked: {without:#?}");
}

/// The app on the AI's screen has a box of its own in front, and that is what gets the keys. It
/// may be another program that shows the box.
#[test]
fn a_question_about_keys_comes_also_with_a_dialog() {
    for (dialog, app) in [("ms-teams.exe", "ms-teams.exe"), ("WindowsTerminal.exe", "WindowsTerminal.exe"), ("WindowsTerminal.exe", "notes.exe")] {
        let scene = Scene::careful();
        scene.pc.world().windows = vec![window(201, dialog, 1), window(200, app, 1), window(100, "letter.exe", 0)];
        scene.pc.world().owners.insert(201, 200);
        let mut seen = scene.seen(1);
        Arc::make_mut(&mut seen.screens[0].seen).windows = glide_core::look::Windows { in_use: 100, on: Some(0), in_front: 200 };
        scene.carries_out(Group { seen: Some(seen), ..scene.group(vec![press("enter")]) });
        assert_eq!(scene.asked.lock().unwrap().len(), 1, "{dialog} in {app}: {:?}", scene.did());
    }
}

/// The same when the AI itself says that it sends something. The person has to see where.
#[test]
fn a_question_about_keys_names_the_app_that_gets_them() {
    let scene = Scene::careful();
    scene.pc.world().windows = vec![window(100, "letter.exe", 0), window(200, "ms-teams.exe", 1)];
    let send = Step { effect: Some("send".into()), ..press("enter") };
    scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![send]) });
    let asked = scene.asked.lock().unwrap().join("\n");
    let gets_them = if scene.did().last().unwrap().ends_with("in 200") { "ms-teams" } else { "letter" };
    assert!(asked.contains(gets_them), "the question was “{asked}”, and then {:?}", scene.did());
}

#[test]
fn nothing_goes_to_a_terminal_or_a_chat_without_a_question() {
    // With a terminal behind the letter, nobody knows where the keys go.
    let scene = Scene::careful();
    scene.leads_to(|w, did| if did.starts_with("press alt+tab") { w.bring(window(300, "cmd.exe", 0)) });
    scene.does(vec![press("alt+tab"), write("del x"), press("enter")]);
    assert_eq!(scene.asked.lock().unwrap().len(), 1);

    // A chat beside it, that gets the click.
    let scene = Scene::careful();
    let steps = vec![click("Meddelande", 500.0, 500.0), write("hej"), press("enter")];
    scene.pc.world().windows = vec![window(100, "letter.exe", 1), window(300, "teams.exe", 0)];
    scene.does(steps);
    assert_eq!(scene.asked.lock().unwrap().len(), 1, "{:?}", scene.did());

    // The Start menu can run anything.
    let scene = Scene::careful();
    scene.does(vec![press("meta")]);
    assert_eq!(scene.asked.lock().unwrap().len(), 1);

    // Another app came forward by itself after the check.
    let scene = Scene::careful();
    scene.leads_to(|w, did| if did.starts_with("press tab") { w.windows[0].app = "cmd.exe" });
    let outcome = scene.does(vec![press("tab"), press("down"), press("enter")]);
    assert!(scene.asked.lock().unwrap().is_empty());
    assert!(!scene.did().iter().any(|did| did.starts_with("press enter")), "{:?} {}", scene.did(), outcome.for_ai());
}

#[test]
fn what_was_approved_is_done() {
    let scene = Scene::careful();
    scene.pc.world().apps.insert("notepad".into(), (Duration::from_millis(50), window(300, "notepad.exe", 0)));
    scene.leads_to(|w, did| if did.starts_with("press ctrl+n") {
        w.paint(0, [200, 0, 300, 40], 90);
        w.windows[0].field = Some(("a new tab", true));
    });
    let outcome = scene.does(vec![with("open", "notepad"), press("ctrl+n"), write("mjölk\nbröd")]);
    assert_eq!(scene.asked.lock().unwrap().len(), 1);
    assert_eq!(scene.typed(300), "mjölk\nbröd", "{}", outcome.for_ai());
}

#[test]
fn the_name_that_was_found_decides_whether_to_ask() {
    let scene = Scene::careful();
    scene.finds(|_, at, _| found(How::Text, "Ta bort", at.unwrap()));
    scene.does(vec![click("Ta bort", 500.0, 500.0)]);
    let asked = scene.asked.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].contains("Ta bort"), "{asked:?}");
}

#[test]
fn a_question_about_a_drag_names_both_ends() {
    let scene = Scene::careful();
    scene.finds(|words, at, _| found(How::Name, words, (at.unwrap().0 + 100, at.unwrap().1)));
    scene.does(vec![drag(("Rapport", 600.0, 320.0), ("Papperskorgen", 800.0, 320.0))]);
    let asked = scene.asked.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].contains("“Rapport” → “Papperskorgen”"), "{asked:?}");
    assert_eq!(scene.did(), ["drag 1636,461 to 2148,461"]);
}

/// New lines are written so that they send nothing, and Enter does.
#[test]
fn a_new_line_in_a_chat_needs_no_question() {
    let scene = Scene::careful();
    scene.pc.world().windows[0].app = "ms-teams.exe";
    scene.does(vec![write("Hej!\nVi ses.")]);
    assert!(scene.asked.lock().unwrap().is_empty(), "{:?}", scene.asked.lock().unwrap());
    scene.does(vec![press("enter")]);
    assert_eq!(scene.asked.lock().unwrap().len(), 1);
}

/// They have said yes to deleting the one that was there. While the pointer is on its way, the
/// list moves on, and another “Radera” is somewhere else.
#[test]
fn a_yes_is_only_for_the_place_that_it_was_about() {
    let scene = Scene::careful();
    let (pc, mut looked) = (scene.pc.clone(), 0);
    let moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    scene.finds(move |words, _, _| {
        looked += 1;
        // The first look was before the question, and this is the one before the click.
        if looked == 2 {
            let moved = moved.clone();
            pc.world().after(60, move |w| {
                w.paint(0, [1200, 690, 160, 60], 90);
                moved.store(true, Ordering::SeqCst);
            });
        }
        found(How::Name, words, (1280, if moved.load(Ordering::SeqCst) { 600 } else { 720 }))
    });
    let outcome = scene.does(vec![Step { effect: Some("delete".into()), ..click("Radera", 500.0, 500.0) }]);
    let clicks: Vec<String> = scene.did().into_iter().filter(|did| did.starts_with("click")).collect();
    let questions = scene.asked.lock().unwrap().len();
    assert!(clicks.is_empty() && questions == 1, "{clicks:?} after {questions} question(s): {}", outcome.for_ai());
}

/// The same for a bin without a name, which the AI could only point at, and for one with almost
/// that name. While the pointer is on its way, the list moves on, and another row is there.
#[test]
fn a_yes_isnt_for_what_comes_there_afterwards() {
    for target in ["", "Radera"] {
        let mut scene = Scene::careful();
        scene.cfg.cursor_speed = crate::config::CursorSpeed::Slow;
        scene.finds(|words, at, _| found(How::Like, words, at.unwrap()));
        let moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (pc, asked, moves, has_moved) = (scene.pc.clone(), scene.asked.clone(), moved.clone(), moved.clone());
        std::thread::spawn(move || {
            while asked.lock().unwrap().is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
            pc.world().after(350, move |w| {
                w.paint(0, [1200, 690, 160, 60], 90);
                moves.store(true, Ordering::SeqCst);
            });
        });
        let wrong = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let clicked = wrong.clone();
        scene.leads_to(move |_, did| clicked.store(did.starts_with("click") && has_moved.load(Ordering::SeqCst), Ordering::SeqCst));
        let outcome = scene.does(vec![Step { effect: Some("delete".into()), ..click(target, 500.0, 500.0) }]);
        assert_eq!(scene.asked.lock().unwrap().len(), 1);
        assert!(!wrong.load(Ordering::SeqCst), "“{target}”, clicked after the list had moved: {}", outcome.for_ai());
        assert!(scene.did().iter().all(|did| !did.starts_with("click")) && outcome.for_ai().contains("since the person was asked"), "{:?} {}", scene.did(), outcome.for_ai());
    }
}

/// They have said yes to dragging one file to the bin. While the pointer is on its way to it, the
/// list moves on.
#[test]
fn a_yes_to_a_drag_isnt_for_what_comes_there_afterwards() {
    let mut scene = Scene::careful();
    scene.cfg.cursor_speed = crate::config::CursorSpeed::Slow;
    let moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (pc, asked, moves, has_moved) = (scene.pc.clone(), scene.asked.clone(), moved.clone(), moved.clone());
    std::thread::spawn(move || {
        while asked.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        pc.world().after(250, move |w| {
            w.paint(0, [1200, 690, 160, 60], 90);
            moves.store(true, Ordering::SeqCst);
        });
    });
    let wrong = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dragged = wrong.clone();
    scene.leads_to(move |_, did| dragged.store(did.starts_with("drag") && has_moved.load(Ordering::SeqCst), Ordering::SeqCst));
    let outcome = scene.does(vec![Step { effect: Some("delete".into()), ..drag(("Rapport", 500.0, 500.0), ("Papperskorgen", 800.0, 320.0)) }]);
    assert_eq!(scene.asked.lock().unwrap().len(), 1);
    assert!(!wrong.load(Ordering::SeqCst), "dragged after the list had moved: {}", outcome.for_ai());
}

/// A letter is in front, and it isn't about that.
#[test]
fn a_question_names_the_app_it_is_about() {
    let send = |step: Step| Step { effect: Some("send".into()), ..step };
    let asked = |scene: &Scene| scene.asked.lock().unwrap().join("\n");
    // The AI clicks in the chat on the other screen.
    let scene = Scene::careful();
    scene.carries_out(Group { seen: Some(scene.seen(1)), ..scene.group(vec![send(click("Skicka", 500.0, 500.0))]) });
    assert!(asked(&scene).contains("chat") && !asked(&scene).contains("letter"), "{}", asked(&scene));
    // It clicks in one app and writes there.
    let scene = Scene::careful();
    scene.pc.world().windows = vec![window(100, "letter.exe", 1), window(300, "teams.exe", 0)];
    scene.does(vec![click("Meddelande", 500.0, 500.0), write("hej"), press("enter")]);
    assert!(asked(&scene).starts_with("In teams"), "{}", asked(&scene));
    // Nobody knows yet where the keys end up.
    let scene = Scene::careful();
    scene.pc.world().apps.insert("teams".into(), (Duration::from_millis(200), window(300, "teams.exe", 0)));
    scene.does(vec![with("open", "teams"), press("ctrl+n"), write("Jag kommer!"), send(press("ctrl+enter"))]);
    assert!(!asked(&scene).is_empty() && !asked(&scene).contains("letter"), "{}", asked(&scene));
}
