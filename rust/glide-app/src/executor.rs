//! Glide's runtime: the conversation with the AI, the microphone, the one place for
//! what is being done on the desktop, Stop, numbers and workflows.
//!
//! The loop in `Runtime::run` never waits for the desktop. Steps are carried out in
//! a task of their own (`steps.rs`), so Glide goes on hearing the person, the AI
//! and the window in the meantime, and any of them can end the steps.

use crate::audio_io::{AudioPlayer, MicCapture, MicEvent};
use crate::config::{AppConfig, ToShow, WorkflowStore};
use crate::desktop::Desktop;
use crate::google::{self, LiveServerEvent, Opening, Screens};
use crate::live::{Call, Doing, Doubt, Live, LiveTurn, Memory, Shown, View, Wrong};
use crate::overlay::{NumberBadge, OverlayHandle};
use crate::person::{is_same_app, Person};
use crate::servers::{UiaClient, UiaControlItem, WhisperManager};
use crate::steps::{Desk, EarlyClick, EarlyStep, Effect, Ended, Group, Origin, Outcome, Ui, no_recording};
use crate::theme::WaveMode;
use glide_core::commands::{asked_to_open, StepOut};
use glide_core::controls::LayoutInput;
use glide_core::lang::t;
use glide_core::numbers_cmd::NumberCmd;
use glide_core::system::MonitorRect;
use glide_core::validate::Step;
use glide_core::{said, tf};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Mutex};

#[derive(Debug, Clone)]
pub struct ApprovalItem {
    pub summary: String,
    pub cost_tag: Option<String>,
}

pub struct ApprovalPrompt {
    pub title: String,
    pub reason: String,
    pub items: Vec<ApprovalItem>,
    pub reply: oneshot::Sender<bool>,
}

pub enum UiEvent {
    Status { text: String, wave: WaveMode },
    ReplyReset,
    ReplyDelta(String),
    ReplyComplete(String),
    Error(String),
    /// A request that ended before it was done. `begun` when some of it was.
    Unfinished { request: String, begun: bool },
    /// What the microphone test heard.
    Heard(Result<String, String>),
    ApprovalNeeded(ApprovalPrompt),
    /// Someone said yes aloud to a question. That isn't enough (ASK-1).
    SaidYes,
    MicState(bool),
    NumbersActive(usize),
    MonitorsUpdated(Vec<MonitorRect>, usize),
    /// What a test of the key found.
    KeyChecked(Result<String, String>),
    DiagnosticReport(String),
}

pub enum AppCommand {
    SendPrompt(String),
    /// Go on with a request that was interrupted.
    Continue(String),
    StopAll,
    ToggleMic,
    /// The shortcut is held down to talk, or let go.
    Talk(bool),
    /// Turn what is said into text, show it and do nothing with it.
    TestMic(bool),
    ToggleNumbers,
    /// Take a drawing away.
    ClearDrawing,
    UpdateConfig(AppConfig),
    /// What to show the AI.
    SelectScreen(ToShow),
    CheckKey(AppConfig),
    RunSelfCheck,
    Shutdown,
}

pub struct RuntimeHandle {
    pub cmd_tx: mpsc::UnboundedSender<AppCommand>,
    pub cancel_flag: Arc<AtomicBool>,
    pub audio_level: Arc<AtomicU32>,
    pub last_target_hwnd: Arc<AtomicU64>,
    pub person: Arc<Person>,
    pub worker: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    /// What the made-up microphone hears.
    #[cfg(test)]
    pub mic: mpsc::UnboundedSender<MicEvent>,
    #[cfg(test)]
    pub overlay: OverlayHandle,
}

impl RuntimeHandle {
    /// Wait for the runtime thread to finish shutting down helpers and flushing config saves.
    pub fn join_shutdown(&self) {
        if let Some(worker) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = worker.join();
        }
    }
}

/// What the AI is told when someone presses Continue.
fn continue_text(request: &str) -> String {
    format!(
        "Continue with this earlier request: “{request}”. Some of it may already be done. \
         Look at the screen first, and don’t repeat what is already done."
    )
}

/// Helps Whisper with the first words, which are often the name of an app.
fn early_hint(lang: &str) -> &'static str {
    match lang {
        "sv" => "Öppna Chrome, Edge, Firefox, Spotify, Word, Excel, Outlook, Teams, Anteckningar och Utforskaren. Skrolla ner.",
        _ => "Open Chrome, Edge, Firefox, Spotify, Word, Excel, Outlook, Teams, Notepad and File Explorer. Scroll down.",
    }
}

/// The app or page that someone is asking a live AI to open, once the words after
/// it show that the name is complete. Nothing else is done before the live AI has
/// heard it all: it does the whole sentence, and only opening and scrolling can safely
/// happen before that.
fn app_for_live(words: &str, lang: &str, allow_all: bool) -> Option<String> {
    if is_the_hint(words) {
        return None;
    }
    let part = glide_core::commands::first_part(words, lang, allow_all)?;
    let step = step_out_to_step(glide_core::commands::parse_local_with_options(&part, lang, allow_all)?);
    let app = (step.action == "open").then_some(step.text)??;
    let app = glide_core::commands::heard_app(&app);
    glide_core::open::surely_opens(&app, allow_all).then_some(app)
}

/// Whisper gives back its hint when it hears someone cough, and nobody has said that.
fn is_the_hint(words: &str) -> bool {
    let first_three = |hint: &'static str| hint.match_indices(',').nth(2).map_or(hint, |(end, _)| &hint[..end]);
    ["sv", "en"].iter().any(|lang| words.trim_start().starts_with(first_three(early_hint(lang))))
}

/// Something that a task leaves for the loop, when there is anything.
type Shared<T> = Arc<std::sync::Mutex<Option<T>>>;

/// Something that is done while someone still talks to a live AI.
enum Early {
    Open(String),
    Scroll(i32),
    /// The only thing with this name.
    Click(String),
}

/// The same hint with what stands on the screen now, since Whisper hears a name far better when it has seen it. It only
/// has room for so much, and reads the last of it.
fn hint_with(names: &[String], lang: &str) -> String {
    const MOST: usize = 45;
    let mut left = MOST;
    let mut said: Vec<&str> = Vec::new();
    // People say the short ones as they are.
    for name in names.iter().map(String::as_str) {
        let words = name.split_whitespace().count();
        let is_plain = name.chars().any(char::is_alphabetic) && !name.contains([',', '.', ':', ';', '?', '!', '(']) && name.chars().count() <= 30;
        if is_plain && words <= 3 && words <= left && !said.iter().any(|one| one.eq_ignore_ascii_case(name)) {
            left -= words;
            said.push(name);
        }
    }
    let hint = early_hint(lang);
    if said.is_empty() {
        return hint.to_string();
    }
    let swedish = lang == "sv";
    let click = if swedish { "Klicka på" } else { "Click on" };
    // Without the first one, a hint that comes back could be a click on something.
    format!("{click} {}, {}. {hint}", glide_core::commands::no_name(swedish), said.join(", "))
}

/// What the words so far surely ask for. `paused` when they have just stopped.
fn early_for_live(words: &str, cfg: &AppConfig, paused: bool) -> Option<Early> {
    let lang = cfg.language.code();
    app_for_live(words, lang, cfg.allow_all)
        .map(Early::Open)
        .or_else(|| glide_core::commands::scroll_so_far(words, lang, paused).filter(|_| !is_the_hint(words)).map(Early::Scroll))
        // Someone who wants to be asked about every click is.
        .or_else(|| glide_core::commands::click_so_far(words, paused).filter(|_| cfg.review != crate::config::ReviewMode::All).map(Early::Click))
}

/// What the bar says while Gemini Live hears the person.
pub fn listening() -> &'static str {
    t("Gemini Live listening…", "Gemini Live lyssnar…")
}

/// What the AI should correct before any of its steps can be done.
fn cant_be_used(steps: &[Step], allow_all: bool) -> Option<String> {
    let check = |steps: &[Step]| glide_core::validate::validate_steps_with_options(&mut steps.to_vec(), true, allow_all).err();
    let why = check(steps)?;
    let which = steps.iter().enumerate().find_map(|(i, step)| {
        let why = check(std::slice::from_ref(step))?;
        Some(format!("Step {} (`{}`): {}", i + 1, glide_core::approval::visible(&step.action), why.said().english))
    });
    Some(google::send_again(steps, &which.unwrap_or_else(|| why.said().english.clone())))
}

/// So many guesses at a name that was heard wrong are told. After that, the AI may know something that Glide doesn't.
const GUESSES: usize = 3;

/// What some steps open first, by the name the AI gives it.
fn first_to_open(steps: &[Step]) -> Option<String> {
    steps.iter().find(|s| s.action == "open").and_then(|s| s.text.as_deref()).map(|name| name.trim().to_lowercase())
}

/// Which screen each step is on. An AI that sees `all` of them, so many, says so for every place, or
/// for the first one of several. Glide never guesses that. One that sees one screen at a time needs to
/// say nothing about it, but it can't mean another one than that (`sees`). `Err` is what the AI has to correct.
fn on_their_screens(mut steps: Vec<Step>, all: Option<usize>, mut sees: Option<usize>) -> Result<Vec<Step>, String> {
    let (mut last, mut opened) = (None, false);
    for (i, step) in steps.iter_mut().enumerate() {
        let which = format!("Step {} (`{}`)", i + 1, glide_core::approval::visible(&step.action));
        let Some(count) = all else {
            if step.action == "switch_screen" {
                sees = None;
            } else if let Some((n, sees)) = step.screen.take().zip(sees).filter(|(n, sees)| *n != *sees as i32 + 1) {
                return Err(format!("{which}: you see screen {} now, and not screen {n}. To do something there, `switch_screen` to it and look first", sees + 1));
            }
            continue;
        };
        // The keyboard decides where the others go, whatever screen the last place was on.
        let has_a_place = crate::steps::has_a_place(step);
        opened |= step.action == "open";
        match step.screen {
            _ if step.action == "switch_screen" => return Err(format!("{which}: you see all screens already. Give `screen` in each step instead")),
            Some(n) if n < 1 || n as usize > count => return Err(format!("{which}: there is no screen {n}. The PC has {count}")),
            Some(n) if has_a_place => last = Some(n),
            // The wheel after `open` is for what comes up, wherever that is.
            None if has_a_place && (step.x.is_some() || !opened) => step.screen = last,
            _ => {}
        }
        if step.screen.is_none() && step.x.is_some() && has_a_place {
            return Err(format!("{which}: `screen` is missing, the number of the screen that `x` and `y` are on"));
        }
    }
    Ok(steps)
}

/// The language of the first words. They are too few for Whisper to tell, and
/// guessing takes it several times longer.
fn early_language(cfg: &AppConfig) -> &'static str {
    if cfg.shows_swedish() {
        "sv"
    } else {
        "en"
    }
}

/// Glide pauses after this many rounds with the AI (RUN-5).
const MAX_ROUNDS: usize = 20;
/// How long numbers can be used (NUM-1).
const NUMBERS_LAST: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Default)]
struct NumberOverlayState {
    active: bool,
    targets: Vec<UiaControlItem>,
    mon: Option<MonitorRect>,
    /// The window the numbers belong to, and when they were shown.
    window: u64,
    shown: Option<std::time::Instant>,
}

/// Whether “klicka på 3” is about Glide's own numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Numbers {
    Shown,
    /// They have been used, or their time was up. Someone may still be looking for theirs.
    JustGone,
    None,
}

impl NumberOverlayState {
    fn now(&self) -> Numbers {
        const LOOKS_FOR: Duration = Duration::from_secs(45);
        match self.shown {
            _ if self.active => Numbers::Shown,
            Some(at) if at.elapsed() < LOOKS_FOR => Numbers::JustGone,
            _ => Numbers::None,
        }
    }
}

/// Numbers belong to one window for a short while (NUM-1, NUM-2).
fn numbers_hold(shown_for: std::time::Duration, window: u64, window_now: u64) -> bool {
    shown_for < NUMBERS_LAST && window == window_now
}

/// What Glide is busy with, for the thread that watches Escape.
#[derive(Default)]
struct Working {
    tasks: std::sync::atomic::AtomicUsize,
    live: AtomicBool,
}

/// Stop on Escape in any app while a task or live conversation runs, and take
/// away a drawing. In Glide's own window Escape closes the top layer first, so
/// that one is left alone.
fn watch_escape(
    pc: Desktop,
    working: Arc<Working>,
    overlay: OverlayHandle,
    cancel: Arc<AtomicBool>,
    cmd_tx: mpsc::UnboundedSender<AppCommand>,
) {
    std::thread::spawn(move || {
        // A press from before the work began doesn't count.
        let mut held = true;
        loop {
            let busy =
                working.tasks.load(Ordering::SeqCst) > 0 || working.live.load(Ordering::SeqCst);
            if !busy && !overlay.drawing_is_up(None) {
                held = true;
                std::thread::sleep(std::time::Duration::from_millis(60));
                continue;
            }
            pc.notice_presses();
            let pressed = pc.escape_pressed();
            if pressed && !held && pc.active_window_pid() != std::process::id() {
                overlay.clear_drawing(None);
                if busy {
                    cancel.store(true, Ordering::SeqCst);
                    if cmd_tx.send(AppCommand::StopAll).is_err() {
                        return;
                    }
                }
            }
            held = pressed;
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    });
}

/// What is being done on the desktop: the AI's steps, a built-in command, numbers,
/// a workflow or an app that is opened early. One at a time (RUN-3).
struct ActiveTaskHandle {
    running: Arc<AtomicBool>,
    /// Set to end it without Stop.
    over: Arc<AtomicBool>,
    /// Set permanently when Stop fires; never cleared for this task even if a later task starts.
    stopped: Arc<AtomicBool>,
    join: tokio::task::JoinHandle<()>,
    kind: Kind,
}

/// What a task is for, which decides what ends it.
enum Kind {
    /// The AI's own steps.
    Steps,
    /// Something without the AI, asked for when `Voice::times` was this.
    Local(u64),
    /// This was opened while someone still talked.
    Early(String),
    /// Something was scrolled or clicked while someone still talked.
    EarlyStep,
}

struct RunningGuard {
    running: Arc<AtomicBool>,
    working: Arc<Working>,
    /// Tells the loop that the place is free.
    free: mpsc::UnboundedSender<()>,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        self.working.tasks.fetch_sub(1, Ordering::SeqCst);
        let _ = self.free.send(());
    }
}

/// Wait for a stopped task to end. Only then may the stop flag be cleared,
/// or a wedged `spawn_blocking` task would carry on alongside the next one (RUN-3).
/// Returns `true` when no stopped task is still running.
async fn end_stopped_task(active: &mut Option<ActiveTaskHandle>, cancel: &AtomicBool) -> bool {
    if !cancel.load(Ordering::SeqCst) {
        return true;
    }
    if let Some(mut t) = active.take() {
        // Never cleared, so not even a step that Windows holds up goes on.
        t.stopped.store(true, Ordering::SeqCst);
        t.over.store(true, Ordering::SeqCst);
        match tokio::time::timeout(Duration::from_secs(5), &mut t.join).await {
            Ok(_) => {}
            Err(_) if !t.running.load(Ordering::SeqCst) => {}
            Err(_) => {
                // The underlying blocking thread may still be interacting with the desktop;
                // keep it tracked and refuse to clear `cancel` until it actually exits.
                *active = Some(t);
                return false;
            }
        }
    }
    true
}

/// Carry a group out without holding up anything else.
async fn carry_out(desk: &Desk, cfg: &AppConfig, group: Group) -> Result<Outcome, Ended> {
    let (desk, cfg) = (desk.clone(), cfg.clone());
    tokio::task::spawn_blocking(move || desk.carry_out(&cfg, &group)).await.unwrap_or_else(|_| Err(broken()))
}

fn broken() -> Ended {
    Ended::Refused(said!(
        "Something went wrong in Glide, so the steps may not have been done",
        "Något gick fel i Glide, så stegen kanske inte gjordes"
    ))
}

/// What came of the AI's steps, with the screen as it is afterwards.
struct Done {
    id: String,
    result: Result<Finished, Ended>,
}

struct Finished {
    outcome: Outcome,
    view: Option<View>,
    /// An enlarged part of a screen, for a click that has to be looked at closely.
    closer: Option<(usize, String)>,
}

/// Start the Tokio background worker that owns audio I/O, overlays, local servers, AI providers, and Win32 execution.
pub fn spawn_runtime(
    initial_cfg: AppConfig,
    pc: Desktop,
    ui: Ui,
    // Only to look at Glide's own pages with `--allow-capture`.
    allow_capture: bool,
) -> RuntimeHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<AppCommand>();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let working = Arc::new(Working::default());
    let person = Arc::new(Person::default());
    let overlay = OverlayHandle::spawn(allow_capture);
    watch_escape(pc.clone(), working.clone(), overlay.clone(), cancel_flag.clone(), cmd_tx.clone());
    let audio_level = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let last_target_hwnd = Arc::new(AtomicU64::new(0));
    let (mic_tx, mic_rx) = mpsc::unbounded_channel();
    let handle = RuntimeHandle {
        #[cfg(test)]
        mic: mic_tx.clone(),
        #[cfg(test)]
        overlay: overlay.clone(),
        cmd_tx: cmd_tx.clone(),
        cancel_flag: cancel_flag.clone(),
        audio_level: audio_level.clone(),
        last_target_hwnd: last_target_hwnd.clone(),
        person: person.clone(),
        worker: std::sync::Mutex::new(None),
    };

    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("glide-worker")
            .build()
            .expect("Failed to start Tokio runtime");
        let desk = Desk {
            rt: rt.handle().clone(),
            uia: Arc::new(Mutex::new(UiaClient::new(&pc))),
            pc,
            overlay,
            last_target: last_target_hwnd,
            screen: Arc::default(),
            cancel: cancel_flag,
            person,
            unwritten: Arc::default(),
            ui,
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            // A key goes to its own company only, never on to another address.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("failed to build HTTP client");
        let (free_tx, free_rx) = mpsc::unbounded_channel();
        let (early_tx, early_rx) = mpsc::unbounded_channel();
        let (look_tx, look_rx) = mpsc::unbounded_channel();
        let (done_tx, done) = mpsc::unbounded_channel();
        let runtime = Runtime {
            cfg: Arc::new(Mutex::new(initial_cfg)),
            ui: desk.ui.clone(),
            desk,
            http,
            whisper: Arc::new(Mutex::new(WhisperManager::new())),
            workflows: Arc::new(Mutex::new(WorkflowStore::load())),
            numbers: Arc::default(),
            working,
            cmd: cmd_tx,
            level: audio_level,
            mic: None,
            mic_tx,
            mic_test: false,
            player: None,
            live: None,
            memory: None,
            // Each conversation gets its own, so nothing from an old one ends up here.
            events: mpsc::unbounded_channel().1,
            done_tx,
            done,
            turn: LiveTurn::default(),
            leaving: None,
            must_go_on: false,
            mended: VecDeque::new(),
            task: None,
            free_tx,
            later: Vec::new(),
            sentence: None,
            reading: Arc::default(),
            early_tx,
            early: Default::default(),
            names: Default::default(),
            note: None,
            talks: None,
            look_again: None,
            looking: Arc::default(),
            look_tx,
            followed: (0, None),
            screens: Vec::new(),
            ai_switched: false,
            someone_talked: false,
            knows_old_settings: false,
            may_come_told: false,
        };
        rt.block_on(runtime.run(Incoming { commands: cmd_rx, mic: mic_rx, free: free_rx, early: early_rx, looks: look_rx }));
    });
    *handle.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
    handle
}

/// What someone has said, as far as Google has put it into words. It may send one sentence
/// in pieces.
struct Sentence {
    words: String,
    /// When the last of it came.
    at: Instant,
    /// So far it's something for Glide itself, such as “stoppa”. It may go on with
    /// “musiken”, and then it's for the AI.
    for_glide: bool,
    /// So far it's “klicka på 3”, when there are no numbers, and the AI has to hear that it's
    /// for it. It may go on, as in “klicka två gånger på filen”.
    number: bool,
    /// It was a stop, and that is done. But the rest of it may come late, as in “sluta” and “ lyssna”.
    stopped: bool,
}

impl Sentence {
    /// Pieces that come closer together than this belong together.
    const ONE: Duration = Duration::from_millis(600);
    /// So long Glide waits for more before it does what it's told.
    const MORE: Duration = Duration::from_millis(350);

    /// Whether a piece goes on from this. Google begins a sentence of its own with a capital
    /// letter and no space before it. “Skriv till Anna, stopp” is a stop, but “klicka på” and
    /// then “ Avbryt” is a button.
    fn goes_on(&self, piece: &str, now: Instant) -> bool {
        let space = piece.starts_with(' ') || self.words.ends_with(' ');
        let in_the_middle = space && !self.words.trim_end().ends_with(['.', '!', '?', ',']);
        let stops = !self.for_glide && glide_core::commands::spoken_stop(piece);
        now - self.at < Self::ONE && (in_the_middle || !(stops || piece.starts_with(char::is_uppercase)))
    }

    fn with(self, piece: &str) -> String {
        let space = if self.words.ends_with(['.', '!', '?']) && !piece.starts_with(' ') { " " } else { "" };
        self.words + space + piece
    }

    /// Someone says stop. Nothing is done, and nothing leaves the PC, until it's known that nothing comes
    /// after it, such as “musiken”.
    fn stops(&self) -> bool {
        !self.stopped && glide_core::commands::spoken_stop(&self.words)
    }
}

/// What someone has said. Google writes other sounds as “<noise>”, also in the middle of it.
fn only_words(piece: &str) -> String {
    let (mut words, mut rest) = (String::new(), piece);
    while let Some((before, sound)) = rest.split_once('<') {
        let Some((_, after)) = sound.split_once('>') else { break };
        words.push_str(before);
        rest = after;
        if words.trim().is_empty() {
            // The space was only there because of the sound.
            rest = rest.trim_start();
        }
    }
    words + rest
}

/// Everything that can happen, apart from what belongs to one conversation.
struct Incoming {
    commands: mpsc::UnboundedReceiver<AppCommand>,
    mic: mpsc::UnboundedReceiver<MicEvent>,
    /// The place for what is being done on the desktop is free again.
    free: mpsc::UnboundedReceiver<()>,
    /// An app that someone is asking for, and in which sentence.
    early: mpsc::UnboundedReceiver<(u64, Early)>,
    /// A look at the screen, and whether to show it even if it's the same.
    looks: mpsc::UnboundedReceiver<(View, bool)>,
}

struct Runtime {
    cfg: Arc<Mutex<AppConfig>>,
    desk: Desk,
    ui: Ui,
    http: reqwest::Client,
    whisper: Arc<Mutex<WhisperManager>>,
    workflows: Arc<Mutex<WorkflowStore>>,
    numbers: Arc<Mutex<NumberOverlayState>>,
    working: Arc<Working>,
    cmd: mpsc::UnboundedSender<AppCommand>,
    level: Arc<AtomicU32>,

    mic: Option<MicCapture>,
    mic_tx: mpsc::UnboundedSender<MicEvent>,
    /// The microphone is on for a test: what it hears is only shown.
    mic_test: bool,
    player: Option<AudioPlayer>,

    live: Option<Live>,
    /// What was said in a written conversation that has rested, for a follow-up.
    memory: Option<(Memory, Instant)>,
    events: mpsc::UnboundedReceiver<LiveServerEvent>,
    done_tx: mpsc::UnboundedSender<Done>,
    done: mpsc::UnboundedReceiver<Done>,
    turn: LiveTurn,
    /// Google closes the connection then, so it's renewed before that when nobody notices.
    leaving: Option<Instant>,
    /// The connection was renewed in the middle of something.
    must_go_on: bool,
    /// When the connection was renewed lately.
    mended: VecDeque<Instant>,

    task: Option<ActiveTaskHandle>,
    free_tx: mpsc::UnboundedSender<()>,
    /// What someone has written, or said to Glide itself, while something was being done.
    /// It comes next.
    later: Vec<String>,
    /// The last thing someone said.
    sentence: Option<Sentence>,
    /// Whisper is reading the first words of a sentence.
    reading: Arc<AtomicBool>,
    early_tx: mpsc::UnboundedSender<(u64, Early)>,
    /// What has been scrolled and clicked while someone still talked, and since when, until the AI asks for something.
    early: Shared<(Vec<EarlyStep>, Instant)>,
    /// What stands on the buttons in a window, and when someone looked. Only for Whisper, on this PC.
    names: Shared<(u64, Instant, Vec<String>)>,
    /// What the AI has to know about the next picture.
    note: Option<String>,
    /// Since when someone has been talking, as far as the loop knows.
    talks: Option<Instant>,
    /// Someone wants a picture that is newer than the one being taken, and also when it shows
    /// nothing new.
    look_again: Option<bool>,
    /// A picture of the screen is being taken.
    looking: Arc<AtomicBool>,
    look_tx: mpsc::UnboundedSender<(View, bool)>,
    /// The window the person worked in last, and which screen it was on.
    followed: (u64, Option<usize>),
    /// The screens that the window knows about.
    screens: Vec<MonitorRect>,
    /// The AI has gone to another screen by itself.
    ai_switched: bool,
    /// Whether anyone was talking the last time it was looked at.
    someone_talked: bool,
    /// The settings have changed since the conversation began.
    knows_old_settings: bool,
    /// The bar only says “Thinking…” because something may come of the last thing they said.
    may_come_told: bool,
}

impl Runtime {
    /// So long the AI may take to ask for what has been scrolled already.
    const DONE_LATELY: Duration = Duration::from_secs(8);
    /// How long a follow-up knows what was said before it.
    const REMEMBERS: Duration = Duration::from_secs(600);

    async fn run(mut self, mut incoming: Incoming) {
        let monitors = self.desk.pc.enum_monitors();
        {
            let c = self.cfg.lock().await;
            let (accent, bg, text) = c.overlay_style.colors();
            self.desk.overlay.set_theme(accent, bg, text);
            let idx = c.screen_index.min(monitors.len().saturating_sub(1));
            self.desk.screen.store(idx, Ordering::SeqCst);
            self.screens = monitors.clone();
            self.ui.tell(UiEvent::MonitorsUpdated(monitors, idx));
        }
        // Warm the Windows app index in the background so the first "open" command is instant.
        std::thread::spawn(glide_core::app_index::warm_app_index);

        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            self.start_next().await;
            // Escape stops these in every app. An AI may say something and end its turn, and
            // ask for more steps a moment later.
            let at_work = self.live.as_ref().is_some_and(|l| !l.typed || l.request.is_some() || l.may_go_on());
            self.working.live.store(at_work || self.may_come(), Ordering::SeqCst);
            let sentence_ends = self.sentence.as_ref().filter(|said| said.for_glide || said.number).map(|said| said.at + Sentence::MORE);
            let stops = self.sentence.as_ref().is_some_and(Sentence::stops);
            tokio::select! {
                // Commands (especially StopAll / Shutdown) take priority over completed tasks.
                biased;
                Some(cmd) = incoming.commands.recv() => {
                    if matches!(cmd, AppCommand::Shutdown) {
                        break;
                    }
                    if matches!(cmd, AppCommand::StopAll) {
                        // A half sentence or stale early transcript must not become a new request.
                        while incoming.mic.try_recv().is_ok() {}
                        while incoming.early.try_recv().is_ok() {}
                    }
                    self.on_command(cmd).await;
                }
                Some(done) = self.done.recv(), if !stops => self.on_done(done).await,
                Some(()) = incoming.free.recv() => {
                    if self.stopped() {
                        // The last thing it told may have come after Stop, which throws away
                        // what was waiting, too.
                        self.later.clear();
                        self.ui.status(t("Stopped.", "Stoppat."), WaveMode::Idle);
                    } else if let Some(ActiveTaskHandle { kind, over, .. }) = &self.task {
                        let (early, over) = (matches!(kind, Kind::Early(_) | Kind::EarlyStep), over.load(Ordering::SeqCst));
                        match self.live.as_ref().is_some_and(Live::is_stopped) {
                            // They have begun to say what they want instead.
                            true if early && !over && self.mic.is_some() => self.ui.status(listening(), WaveMode::Listening),
                            // What was stopped may have said something else last.
                            is_stopped => if early || (over && is_stopped) { self.shows_who_listens() }
                        }
                        // It may have come up just in time for the AI to see it before it begins.
                        if early && !over && !self.turn.ai_is_heard() {
                            // Otherwise it sees another part of the page than before, and scrolls once more.
                            self.note = matches!(kind, Kind::EarlyStep).then(|| self.early.lock().unwrap().as_ref().map(|(been, _)| been.iter().map(EarlyStep::for_ai).collect::<Vec<_>>().join(" "))).flatten();
                            self.look(false).await;
                        }
                    }
                    for words in std::mem::take(&mut self.later) {
                        // One at a time, or the next one would end this one as it begins.
                        if self.busy() {
                            self.later.push(words);
                        } else {
                            self.on_prompt(words).await;
                        }
                    }
                }
                Some((sentence, early)) = incoming.early.recv() => match early {
                    Early::Open(app) => self.open_early(sentence, app).await,
                    early => self.do_early(sentence, early).await,
                },
                Some(event) = self.events.recv() => self.on_live(event).await,
                _ = tokio::time::sleep_until(sentence_ends.unwrap_or_else(Instant::now).into()), if sentence_ends.is_some() => {
                    self.sentence_is_over().await;
                }
                Some(event) = incoming.mic.recv() => self.on_mic(event).await,
                Some((view, even_if_same)) = incoming.looks.recv(), if !stops => {
                    self.on_look(view, even_if_same);
                    if let Some(even_if_same) = self.look_again.take() {
                        self.look(even_if_same).await;
                    }
                }
                _ = tick.tick() => self.on_tick().await,
            }
        }
        self.desk.cancel.store(true, Ordering::SeqCst);
        self.desk.overlay.shutdown();
        if let Some(m) = self.mic.take() {
            m.stop_and_discard();
        }
        self.live = None;
        if let Some(p) = self.player.take() {
            p.interrupt();
        }
        self.whisper.lock().await.stop().await;
        self.desk.uia.lock().await.stop().await;
    }

    fn stopped(&self) -> bool {
        self.desk.cancel.load(Ordering::SeqCst)
    }

    /// Something is being done on the desktop.
    fn busy(&self) -> bool {
        self.task.as_ref().is_some_and(|t| t.running.load(Ordering::SeqCst))
    }

    /// Do something in the one place there is for that.
    fn occupy(&mut self, kind: Kind, over: Arc<AtomicBool>, stopped: Arc<AtomicBool>, work: impl Future<Output = ()> + Send + 'static) {
        let running = Arc::new(AtomicBool::new(true));
        self.working.tasks.fetch_add(1, Ordering::SeqCst);
        let guard = RunningGuard { running: running.clone(), working: self.working.clone(), free: self.free_tx.clone() };
        let join = tokio::spawn(async move {
            let _guard = guard;
            work.await;
        });
        self.task = Some(ActiveTaskHandle { running, over, stopped, join, kind });
    }

    // ------------------------------------------------------------ the window

    async fn on_command(&mut self, cmd: AppCommand) {
        match cmd {
            AppCommand::Shutdown => {}
            AppCommand::StopAll => self.stop_all().await,
            AppCommand::ClearDrawing => self.desk.overlay.clear_drawing(None),
            AppCommand::ToggleNumbers => {
                // Whoever works on the desktop needs it for themselves.
                if self.busy() {
                    return;
                }
                let on = self.numbers.lock().await.active;
                if on {
                    hide_numbers(&self.numbers, &self.desk).await;
                } else {
                    // An earlier stop is over, since nothing is being done.
                    self.desk.cancel.store(false, Ordering::SeqCst);
                    let cfg = self.cfg.lock().await.clone();
                    let numbers = self.numbers.clone();
                    let desk = self.desk.clone();
                    let ui = self.ui.clone();
                    let over = Arc::new(AtomicBool::new(false));
                    let stopped = Arc::new(AtomicBool::new(false));
                    let over_task = over.clone();
                    let kind = Kind::Local(self.desk.person.voice.times());
                    self.occupy(kind, over, stopped, async move {
                        match show_numbers(&cfg, &numbers, &desk, &over_task).await {
                            Ok(msg) => ui.status(msg, WaveMode::Idle),
                            Err(e) => ui.tell(UiEvent::Error(e)),
                        }
                    });
                }
            }
            AppCommand::UpdateConfig(new_cfg) => {
                let _ = new_cfg.save();
                let (accent, bg, text) = new_cfg.overlay_style.colors();
                self.desk.overlay.set_theme(accent, bg, text);
                if !cfg!(test) {
                    let _ = glide_core::system::set_open_at_login(new_cfg.open_at_login);
                }
                let mut cfg = self.cfg.lock().await;
                // Someone may have said “switch screen”, which the window doesn't know.
                let new_cfg = AppConfig { screen_index: cfg.screen_index, ..new_cfg };
                // An AI hears about the settings when a conversation begins. So it goes on in
                // a new one as soon as nothing is going on, as when Google says goodbye.
                if self.live.is_some() && Live::begins_differently(&cfg, &new_cfg) {
                    self.leaving = Some(Instant::now() + Duration::from_secs(60));
                    self.knows_old_settings = true;
                }
                *cfg = new_cfg;
            }
            AppCommand::SelectScreen(choice) => {
                let mons = self.desk.pc.enum_monitors();
                let shows_all = {
                    let mut c = self.cfg.lock().await;
                    c.choose(choice, mons.len());
                    let _ = c.save();
                    c.shows_all_screens()
                };
                // It counts at once, wherever the AI has looked or is at work.
                self.ai_switched = true;
                self.begin_anew().await;
                if let Some(doing) = self.live.as_mut().and_then(|live| live.doing.as_mut()) {
                    doing.they_chose_a_screen = true;
                }
                let index = self.desk.screen.load(Ordering::SeqCst);
                let several = mons.len() > 1;
                self.ui.tell(UiEvent::MonitorsUpdated(mons, index));
                match self.live.as_ref().map(|live| live.sees_all) {
                    // Pictures of a screen that they want to keep for themselves may be on their way to
                    // Google, and the AI may ask for something there. None of that counts in a new one.
                    Some(true) if !shows_all => self.begin_again().await,
                    // This can wait until nobody notices.
                    Some(false) if shows_all && several => {
                        self.leaving = Some(Instant::now() + Duration::from_secs(60));
                        self.knows_old_settings = true;
                    }
                    _ => {}
                }
            }
            AppCommand::CheckKey(test_cfg) => {
                let (http, ui) = (self.http.clone(), self.ui.clone());
                tokio::spawn(async move { ui.tell(UiEvent::KeyChecked(google::check_key(&http, &test_cfg).await)) });
            }
            AppCommand::RunSelfCheck => {
                let (cfg, uia, ui) = (self.cfg.clone(), self.desk.uia.clone(), self.ui.clone());
                tokio::spawn(async move {
                    let report = run_diagnostics(&cfg, &uia).await;
                    ui.tell(UiEvent::DiagnosticReport(report));
                });
            }
            AppCommand::ToggleMic => self.microphone(self.mic.is_none(), false).await,
            AppCommand::Talk(want) => {
                // Letting go of the shortcut ends a sentence, not the conversation.
                if want || self.live.is_none() {
                    self.microphone(want, false).await;
                }
            }
            AppCommand::TestMic(want) => self.microphone(want, true).await,
            AppCommand::Continue(request) => self.ask(continue_text(&request), request).await,
            AppCommand::SendPrompt(prompt) => self.on_prompt(prompt.trim().to_string()).await,
        }
    }

    async fn stop_all(&mut self) {
        self.desk.cancel.store(true, Ordering::SeqCst);
        self.end_the_job().await;
        self.end_conversation();
        // Nothing of it goes into the next one.
        self.memory = None;
        self.ui.status(t("Stopped.", "Stoppat."), WaveMode::Idle);
    }

    /// Someone says stop, or writes it. While Glide listens, that ends what is being done and what
    /// they had asked for, and they can say what they want instead. The red square and Escape end
    /// the microphone and the conversation, too, and so does “sluta lyssna”.
    async fn stop_the_job(&mut self, words: &str, wrote: bool) {
        let Some(live) = self.live.as_mut().filter(|_| self.mic.is_some() && !glide_core::commands::stops_listening(words)) else {
            // At once, so that nothing more is done before the loop gets to it.
            self.desk.cancel.store(true, Ordering::SeqCst);
            let _ = self.cmd.send(AppCommand::StopAll);
            return;
        };
        let voice = &self.desk.person.voice;
        if wrote {
            // That goes for what they have just said, too, though Google may not have the words yet. And
            // it can't know that the AI is to be silent.
            voice.wrote();
            live.stops(words, voice.times(), Some(Instant::now()));
            self.turn.next_sentence();
            self.sentence = None;
            if let Some(player) = &self.player {
                player.interrupt();
            }
        } else {
            live.stops(words, voice.worded(), None);
        }
        self.must_go_on = false;
        self.end_the_job().await;
        self.shows_who_listens();
    }

    /// End what is being done, and take away what is shown.
    async fn end_the_job(&mut self) {
        hide_numbers(&self.numbers, &self.desk).await;
        if let Some(task) = &self.task {
            task.stopped.store(true, Ordering::SeqCst);
            task.over.store(true, Ordering::SeqCst);
        }
        self.later.clear();
        self.early.lock().unwrap().take();
        self.desk.person.new_words.store(false, Ordering::SeqCst);
    }

    /// End the conversation, the microphone and the steps that belong to it.
    fn end_conversation(&mut self) {
        if let Some(p) = self.player.take() {
            p.interrupt();
        }
        if let Some(m) = self.mic.take() {
            m.stop_and_discard();
        }
        self.mic_test = false;
        self.turn.next_sentence();
        (self.live, self.sentence) = (None, None);
        self.events = mpsc::unbounded_channel().1;
        (self.done_tx, self.done) = mpsc::unbounded_channel();
        (self.leaving, self.must_go_on) = (None, false);
        self.desk.person.voice.silence();
        self.level.store(0.0f32.to_bits(), Ordering::Relaxed);
        self.ui.tell(UiEvent::MicState(false));
    }

    /// Someone wrote something and pressed Enter.
    async fn on_prompt(&mut self, words: String) {
        if words.is_empty() {
            return;
        }
        if glide_core::commands::spoken_stop(&words) {
            self.stop_the_job(&words, true).await;
            return;
        }
        if !end_stopped_task(&mut self.task, &self.desk.cancel).await {
            self.ui.tell(UiEvent::Error(t("Previous desktop action is still stopping. Wait a moment and try again.", "Föregående åtgärd håller fortfarande på att stoppas. Vänta ett ögonblick och försök igen.").to_string()));
            return;
        }
        // One at a time (RUN-3), and in order. The task notices the new words and ends.
        if self.busy() || !self.later.is_empty() {
            self.desk.person.new_words.store(true, Ordering::SeqCst);
            // The AI may have asked for the same steps twice, or for more of them.
            if let Some(live) = self.live.as_mut() {
                live.throw_away_steps();
            }
            self.do_after_this(words);
            return;
        }
        let cfg = self.cfg.lock().await.clone();
        let numbers = self.numbers.lock().await.now();
        let (asked, has_ai) = (words.clone(), cfg.ready_key().is_ok());
        let may_know = the_ai_may_know(&words, numbers, &cfg);
        let local = tokio::task::spawn_blocking(move || needs_no_ai(&asked, numbers, &cfg, has_ai));
        if local.await.unwrap_or(false) {
            self.desk.cancel.store(false, Ordering::SeqCst);
            if may_know {
                self.remember_asking_glide(&words);
            }
            self.do_locally(words);
        } else {
            let number = is_a_number(&words, &*self.cfg.lock().await);
            self.ask(if number { number_for_the_ai(&words) } else { words.clone() }, words).await;
        }
    }

    /// End what is being done, and do this as soon as it has.
    fn do_after_this(&mut self, words: String) {
        if let Some(task) = &self.task {
            task.over.store(true, Ordering::SeqCst);
        }
        self.later.push(words);
    }

    /// “Öppna Anteckningar”, and then “och skriv hej”: the AI goes on from what Glide did
    /// without it.
    fn remember_asking_glide(&mut self, words: &str) {
        match self.live.as_mut() {
            Some(live) => {
                live.memory.glide_did(words);
                live.owe(format!("Just before this, the user asked Glide itself for “{words}”."));
            }
            None => {
                let lately = self.memory.take().filter(|(_, at)| at.elapsed() < Self::REMEMBERS);
                let mut memory = lately.map(|(memory, _)| memory).unwrap_or_default();
                memory.glide_did(words);
                self.memory = Some((memory, Instant::now()));
            }
        }
    }

    /// Do something that needs no AI.
    fn do_locally(&mut self, words: String) {
        let person = &self.desk.person;
        person.new_words.store(false, Ordering::SeqCst);
        person.acted.store(false, Ordering::SeqCst);
        let over = Arc::new(AtomicBool::new(false));
        let local = Local {
            cfg: self.cfg.clone(),
            desk: self.desk.clone(),
            workflows: self.workflows.clone(),
            numbers: self.numbers.clone(),
            over: over.clone(),
        };
        let kind = Kind::Local(self.desk.person.voice.times());
        self.occupy(kind, over, Default::default(), async move { local.carry_out(words).await });
    }

    /// Send written words to the AI. `request` is what the person sees as theirs.
    async fn ask(&mut self, words: String, request: String) {
        if !end_stopped_task(&mut self.task, &self.desk.cancel).await {
            self.ui.tell(UiEvent::Error(t("Previous desktop action is still stopping. Wait a moment and try again.", "Föregående åtgärd håller fortfarande på att stoppas. Vänta ett ögonblick och försök igen.").to_string()));
            return;
        }
        self.turn.next_sentence();
        let cfg = self.cfg.lock().await.clone();
        self.ui.tell(UiEvent::ReplyReset);
        self.desk.overlay.clear_drawing(None);
        let key = match cfg.ready_key() {
            Ok(key) => key,
            Err(why) => {
                self.ui.tell(UiEvent::Error(why));
                self.ui.ready();
                return;
            }
        };
        self.desk.cancel.store(false, Ordering::SeqCst);
        let person = self.desk.person.clone();
        person.new_words.store(false, Ordering::SeqCst);
        person.acted.store(words != request, Ordering::SeqCst);
        person.voice.wrote();
        if self.knows_old_settings && self.live.as_ref().is_some_and(|live| live.typed && live.request.is_none() && live.doing.is_none()) {
            self.rest();
        }
        if self.live.is_none() {
            self.begin(&cfg, &key, true);
            self.turn.person_begins();
        }
        self.begin_anew().await;
        let screen = self.follow().await;
        // A question about the conversation itself needs no picture.
        let view = match glide_core::conversation::is_conversation_followup(&words) {
            true => None,
            false => self.view(screen).await,
        };
        self.desk.wake();
        let Some(live) = self.live.as_mut() else { return };
        // What it asked for before this was read is out of date.
        live.throw_away_steps();
        live.last.is_for_an_earlier_request();
        live.person_spoke();
        live.is_asked_for_more();
        // What is left of an earlier request may be something else to open.
        let to_open = (words == request).then(|| asked_to_open(&request, cfg.language.code(), cfg.allow_all)).flatten();
        live.to_open = to_open.map(|name| (name, person.voice.times()));
        live.memory.person(&request);
        (live.request, live.begun) = (Some(request), false);
        live.text.is_over();
        let news = view.map(|view| live.news(view, &[]));
        live.write(&words, news);
        self.ui.status(t("Thinking…", "Tänker…"), WaveMode::Thinking);
    }

    /// Begin a conversation. A follow-up knows what was said just before it.
    fn begin(&mut self, cfg: &AppConfig, key: &str, typed: bool) {
        let memory = self.memory.take().filter(|(_, at)| at.elapsed() < Self::REMEMBERS).map(|(memory, _)| memory);
        let screens = Screens::new(&self.desk.pc.enum_monitors(), cfg.shows_all_screens());
        let opening = Opening { screens, ..Default::default() };
        let (live, events) = Live::begin(cfg, key, typed, memory.unwrap_or_default(), opening);
        (self.live, self.events) = (Some(live), events);
        (self.done_tx, self.done) = mpsc::unbounded_channel();
        (self.leaving, self.must_go_on, self.knows_old_settings) = (None, false, false);
        self.mended.clear();
    }

    // ------------------------------------------------------------ the microphone

    /// Turn the microphone on or off, to talk or only to test it.
    async fn microphone(&mut self, want: bool, test: bool) {
        if want == self.mic.is_some() {
            return;
        }
        if !want {
            self.mute();
            return;
        }
        // A Stop from before this belongs to the past.
        if !end_stopped_task(&mut self.task, &self.desk.cancel).await {
            self.ui.tell(UiEvent::Error(t("Previous desktop action is still stopping. Wait a moment and try again.", "Föregående åtgärd håller fortfarande på att stoppas. Vänta ett ögonblick och försök igen.").to_string()));
            return;
        }
        self.desk.cancel.store(false, Ordering::SeqCst);
        // The microphone may have been turned off in the middle of a sentence, and nobody told the end of that.
        self.turn.did_early = false;
        let cfg = self.cfg.lock().await.clone();
        let mut is_new = test;
        if test {
            // A test never leaves the PC.
            self.live = None;
        } else {
            let key = match cfg.ready_key() {
                Ok(key) => key,
                Err(why) => {
                    self.ui.tell(UiEvent::Error(why));
                    return;
                }
            };
            if self.live.is_none() {
                self.begin(&cfg, &key, false);
                is_new = true;
            }
            if let Some(live) = self.live.as_mut() {
                // Someone who wrote first can go on by talking.
                live.typed = false;
                live.person_spoke();
                live.text.is_over();
            }
            let screen = self.follow().await;
            if let Some(live) = self.live.as_mut() {
                live.must_look_at(screen);
            }
            // It could cut the AI off while it talks. Then one goes as soon as they say something.
            if !self.turn.ai_is_heard() {
                self.look(true).await;
            }
            self.desk.wake();
            // Only start speaker output when user wants voice replies (`Text only` stays silent!)
            self.player = cfg.gemini_live_reply_audio.then(|| AudioPlayer::start(self.level.clone()).ok()).flatten();
        }
        if test || cfg.act_while_speaking {
            // Load it now, or the first sentence is over before it's ready.
            let whisper = self.whisper.clone();
            tokio::spawn(async move {
                let _ = whisper.lock().await.ensure_started().await;
            });
        }
        self.turn.person_begins();
        self.turn.next_sentence();
        match self.listen(&cfg, test) {
            Ok(mic) => {
                self.mic = Some(mic);
                self.mic_test = test;
                self.ui.tell(UiEvent::MicState(true));
                match test {
                    true => self.ui.status(t("Listening…", "Lyssnar…"), WaveMode::Listening),
                    // What is being done tells how it goes.
                    false if self.busy() => {}
                    false => self.shows_who_listens(),
                }
            }
            Err(e) => {
                match is_new {
                    true => self.end_conversation(),
                    // What they asked for before that goes on.
                    false => self.mute(),
                }
                self.ui.tell(if test { UiEvent::Heard(Err(e)) } else { UiEvent::Error(e) });
            }
        }
    }

    /// The microphone is off, or gone. What is being done goes on, and so does the conversation,
    /// as if they wrote: Glide says nothing aloud, and they can write a follow-up.
    fn mute(&mut self) {
        if let Some(mic) = self.mic.take() {
            mic.stop_and_discard();
        }
        if let Some(player) = self.player.take() {
            player.interrupt();
        }
        self.mic_test = false;
        self.turn.next_sentence();
        self.level.store(0.0f32.to_bits(), Ordering::Relaxed);
        self.desk.person.voice.hears_no_more(Instant::now());
        self.ui.tell(UiEvent::MicState(false));
        let at_work = self.live.as_mut().is_some_and(Live::goes_on_in_writing);
        // What is being done tells how it goes.
        if !self.busy() {
            self.shows_who_listens();
        }
        self.may_come_told = !at_work && self.may_come();
    }

    /// The microphone is off, and the last thing they said may still lead to something. They have to
    /// be able to stop that, also in Glide's own window.
    fn may_come(&self) -> bool {
        /// Google may never say that a turn is over, and then nothing comes of it.
        const MOST: Duration = Duration::from_secs(20);
        let voice = &self.desk.person.voice;
        let just_said = || voice.talks_since(Instant::now()).is_some();
        voice.off_since().is_some_and(|at| at.elapsed() < MOST)
            && self.live.as_ref().is_some_and(|live| live.typed && (live.owes_an_answer() || just_said()))
    }

    /// What the bar says when nothing is being done.
    fn shows_who_listens(&self) {
        let at_work = self.live.as_ref().is_some_and(|live| live.request.is_some()) || self.may_come();
        match self.mic.is_some() {
            // It has to be clear that the microphone is still on.
            true if self.live.as_ref().is_some_and(Live::is_stopped) => {
                self.ui.status(t("Stopped. Still listening…", "Stoppat. Lyssnar vidare…"), WaveMode::Listening);
            }
            true => self.ui.status(listening(), WaveMode::Listening),
            false if at_work => self.ui.status(t("Thinking…", "Tänker…"), WaveMode::Thinking),
            false => self.ui.ready(),
        }
    }

    fn listen(&self, cfg: &AppConfig, test: bool) -> Result<MicCapture, String> {
        MicCapture::start(
            16_000,
            !test,
            !test && cfg.act_while_speaking,
            Some(cfg.mic_device.trim()).filter(|name| !name.is_empty()),
            self.level.clone(),
            self.player.as_ref().map(AudioPlayer::playback_peak),
            (!test).then(|| self.desk.person.clone()),
            self.mic_tx.clone(),
        )
    }

    async fn on_mic(&mut self, event: MicEvent) {
        // The last sound may come when the microphone is off.
        if self.mic.is_none() {
            return;
        }
        match event {
            MicEvent::LivePcm16(pcm) => {
                if let Some(live) = self.live.as_mut() {
                    live.hear(pcm);
                }
                // What someone says may be over soon, and the AI needs a picture before that.
                let talks = self.desk.person.voice.talking_since();
                if talks.is_some() && talks != self.talks {
                    self.look_at_names().await;
                    self.on_tick().await;
                }
                self.talks = talks;
            }
            MicEvent::LiveSentenceEnd => {
                self.turn.next_sentence();
                self.turn.did_early = false;
            }
            event @ (MicEvent::PartialWav(_) | MicEvent::PausedWav(_)) => {
                let paused = matches!(event, MicEvent::PausedWav(_));
                let (MicEvent::PartialWav(wav) | MicEvent::PausedWav(wav)) = event else { return };
                if self.live.is_none()
                    || !self.turn.may_listen()
                    || self.busy()
                    || wav.len() > LiveTurn::START_BYTES
                    || self.reading.swap(true, Ordering::SeqCst)
                {
                    return;
                }
                // Apart from the loop, which has to keep the sound going to Google.
                let cfg = self.cfg.lock().await.clone();
                let (whisper, reading) = (self.whisper.clone(), self.reading.clone());
                let (tell, sentence) = (self.early_tx.clone(), self.turn.sentence);
                let window = self.desk.window_in_use();
                let names = self.names.lock().unwrap().as_ref().filter(|(of, ..)| *of == window).map(|(.., names)| names.clone()).unwrap_or_default();
                tokio::spawn(async move {
                    let lang = early_language(&cfg);
                    let heard = whisper.lock().await.transcribe(wav, lang, &hint_with(&names, lang)).await;
                    reading.store(false, Ordering::SeqCst);
                    // Without Whisper, the live AI does it all by itself.
                    let Ok(words) = heard else { return };
                    let early = tokio::task::spawn_blocking(move || early_for_live(&words, &cfg, paused));
                    if let Ok(Some(early)) = early.await {
                        let _ = tell.send((sentence, early));
                    }
                });
            }
            MicEvent::UtteranceWav(wav) if self.mic_test => {
                if let Some(m) = self.mic.take() {
                    m.stop_and_discard();
                }
                self.mic_test = false;
                self.level.store(0.0f32.to_bits(), Ordering::Relaxed);
                self.ui.tell(UiEvent::MicState(false));
                self.ui.status(t("Transcribing locally…", "Gör tal till text…"), WaveMode::Thinking);
                let lang = self.cfg.lock().await.language.code();
                let heard = self.whisper.lock().await.transcribe(wav, lang, "").await;
                self.ui.tell(UiEvent::Heard(heard));
                self.ui.ready();
            }
            MicEvent::UtteranceWav(_) => {}
        }
    }

    /// Open something that someone has asked a live AI for, while they still talk.
    async fn open_early(&mut self, sentence: u64, app: String) {
        // One at a time (RUN-3), and never after Stop, mute, or in a typed conversation.
        if self.mic.is_none()
            || !self.live.as_ref().is_some_and(|l| !l.typed)
            || !self.turn.may_open(sentence)
            || self.busy()
            || self.stopped()
        {
            return;
        }
        self.turn.acted = true;
        let desk = self.desk.clone();
        let cfg = self.cfg.lock().await.clone();
        let step = Step { action: "open".into(), text: Some(app.clone()), ..Default::default() };
        let group = Group::of(Origin::LocalCommand, vec![step]);
        self.occupy(Kind::Early(app.clone()), group.over.clone(), group.stopped.clone(), async move {
            // If it doesn't work, the live AI tries again and tells why.
            if let Ok(outcome) = carry_out(&desk, &cfg, group).await {
                if let Some(window) = outcome.window {
                    desk.screen.store(outcome.screen, Ordering::SeqCst);
                    desk.person.opened(&app, window);
                }
            }
        });
    }

    /// See what stands on the buttons as someone begins to talk, so that Whisper can hear those words.
    async fn look_at_names(&self) {
        const NEW: Duration = Duration::from_secs(5);
        let window = self.desk.window_in_use();
        let is_new = self.names.lock().unwrap().as_ref().is_some_and(|(of, at, names)| {
            // A browser only tells about its own buttons until the page has woken.
            let is_asleep = (1..4).contains(&names.len());
            *of == window && !is_asleep && at.elapsed() < NEW
        });
        if is_new || self.live.is_none() || !self.turn.may_listen() || self.busy() || !self.cfg.lock().await.act_while_speaking {
            return;
        }
        // Nobody asks again meanwhile, and not for a while in an app that is slow to tell.
        *self.names.lock().unwrap() = Some((window, Instant::now(), Vec::new()));
        let (desk, names) = (self.desk.clone(), self.names.clone());
        tokio::spawn(async move {
            let Some(mon) = desk.pc.monitor_for_window(window) else { return };
            let at = desk.pc.middle_of(window).filter(|_| !desk.pc.in_front(window));
            let seen = desk.uia.lock().await.names(mon, at).await.unwrap_or_default();
            *names.lock().unwrap() = Some((window, Instant::now(), seen));
        });
    }

    /// Scroll the window that someone works in, or click something in it, while they still talk.
    async fn do_early(&mut self, sentence: u64, early: Early) {
        if self.mic.is_none()
            || !self.live.as_ref().is_some_and(|l| !l.typed)
            || !self.turn.may_open(sentence)
            || self.turn.did_early
            || self.busy()
            || self.stopped()
        {
            return;
        }
        let cfg = self.cfg.lock().await.clone();
        if matches!(early, Early::Click(_)) && cfg.review == crate::config::ReviewMode::All {
            return;
        }
        // An AI that has been shown another screen would scroll there.
        let screen = self.follow().await;
        if followed_now(&self.desk).1 != Some(screen) {
            return;
        }
        (self.turn.acted, self.turn.did_early) = (true, true);
        let (desk, done) = (self.desk.clone(), self.early.clone());
        let (over, stopped, began) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Instant::now());
        self.occupy(Kind::EarlyStep, over.clone(), stopped.clone(), async move {
            let new = match early {
                Early::Open(_) => None,
                Early::Scroll(dy) => {
                    let step = Step { action: "scroll".into(), dy: Some(dy.into()), ..Default::default() };
                    // When nothing moves, the AI finds what they mean.
                    let outcome = carry_out(&desk, &cfg, Group { over, stopped, ..Group::of(Origin::Early, vec![step]) }).await.ok();
                    outcome.and_then(|outcome| outcome.scrolled).map(EarlyStep::Scroll)
                }
                Early::Click(said) => click_early(&desk, &cfg, said, screen, over, stopped).await.map(EarlyStep::Click),
            };
            if let Some(new) = new {
                let mut done = done.lock().unwrap();
                let before = done.take().filter(|(_, at)| at.elapsed() < Self::DONE_LATELY);
                *done = Some((new.after(before.map(|(before, _)| before).unwrap_or_default()), began));
            }
        });
    }

    // ------------------------------------------------------------ the AI

    async fn on_live(&mut self, event: LiveServerEvent) {
        let now = Instant::now();
        let person = self.desk.person.clone();
        let Some(live) = self.live.as_mut() else { return };
        // While steps are being done, they tell how it goes.
        let quiet = live.typed || live.doing.is_some();
        match event {
            LiveServerEvent::Ready => {
                live.was_ready = true;
                if live.is_stopped() {
                    self.shows_who_listens();
                } else if !quiet {
                    self.ui.status(t("Gemini Live connected", "Gemini Live är ansluten"), WaveMode::Listening);
                }
            }
            LiveServerEvent::TurnOver => {
                live.silenced = false;
                self.turn.ai_pauses();
                live.text.ends(now);
                // It has nothing to ask for because of what they said.
                if live.waiting.is_empty() && !self.busy() {
                    self.early.lock().unwrap().take();
                }
                let Some(live) = self.live.as_mut() else { return };
                if live.turn_over(now) && (person.voice.talking_since().is_some() || !live.asks_for_the_rest()) {
                    self.request_is_done();
                }
            }
            LiveServerEvent::SaidAll => live.has_said_all(),
            LiveServerEvent::AudioPcm24k(_) | LiveServerEvent::TextDelta(_) if live.silenced => {}
            LiveServerEvent::AudioPcm24k(pcm) => {
                self.turn.ai_talks();
                live.replies();
                if let Some(p) = &self.player {
                    p.push_pcm16(&pcm, 24_000);
                }
                if !quiet && glide_core::audio::is_loud(&pcm) {
                    self.ui.status(t("Speaking…", "Pratar…"), WaveMode::Speaking);
                }
            }
            LiveServerEvent::TextDelta(text) => {
                live.writes();
                let anew = live.text.starts_anew(now);
                live.memory.ai(&text, anew);
                if anew {
                    self.ui.tell(UiEvent::ReplyReset);
                }
                self.ui.tell(UiEvent::ReplyDelta(text));
            }
            LiveServerEvent::Interrupted => {
                live.silenced = false;
                self.turn.person_begins();
                live.text.is_over();
                live.was_interrupted();
                if let Some(p) = &self.player {
                    p.interrupt();
                }
                if !quiet {
                    self.ui.status(t("Listening…", "Lyssnar…"), WaveMode::Listening);
                }
            }
            LiveServerEvent::Voice(true) => person.voice.google_hears(now),
            LiveServerEvent::Voice(false) => person.voice.google_heard(now),
            LiveServerEvent::InputTranscript(piece) => self.on_words(piece).await,
            LiveServerEvent::ToolCall { id, steps, at } => self.on_call(id, steps, at).await,
            LiveServerEvent::TakenBack(ids) => live.take_back(&ids, person.question.is_up()),
            LiveServerEvent::Leaving(left) => self.leaving = now.checked_add(left),
            LiveServerEvent::Arrived(words, at, gen) => live.has_arrived(words, at, gen),
            LiveServerEvent::NeverSent => live.forget_pictures(),
            LiveServerEvent::Closed { why, again } => self.on_closed(why, again).await,
        }
    }

    /// What someone said, in words. Google sends this when the sentence is over, and it may
    /// come in pieces.
    async fn on_words(&mut self, piece: String) {
        self.turn.next_sentence();
        let piece = only_words(&piece);
        let now = Instant::now();
        // A full stop that comes late is nothing that anyone has said.
        let goes_on = self.sentence.as_ref().is_some_and(|said| !said.stopped) && !piece.trim().is_empty();
        let is_said = piece.contains(char::is_alphanumeric) || goes_on;
        if !is_said || self.live.as_ref().is_some_and(|live| live.is_from_before_the_stop(self.desk.person.voice.has_words_for(now), now)) {
            return;
        }
        let mut before = self.sentence.take();
        if before.as_ref().is_some_and(|said| !said.goes_on(&piece, now)) {
            // What was said before that was all of it.
            self.sentence = before.take();
            self.sentence_is_over().await;
            if self.stopped() {
                return;
            }
        }
        let was_for_the_ai = before.as_ref().is_some_and(|said| !said.for_glide);
        let words = before.map_or(piece.clone(), |said| said.with(&piece));
        let heard = words.trim().to_string();
        let cfg = self.cfg.lock().await.clone();
        let numbers = self.numbers.lock().await.now();
        let stops = glide_core::commands::spoken_stop(&heard);
        let person = self.desk.person.clone();
        if stops && !glide_core::commands::stops_listening(&heard) && person.voice.is_older_than_what_they_wrote(now) {
            // What it was about has ended already, and what they wrote is what they want instead.
            return;
        }
        let for_glide = stops || glide_core::workflow::only_by_typing(&heard) || for_glide_itself(&heard, numbers, &cfg);
        self.sentence = Some(Sentence { words, at: now, for_glide, number: !for_glide && is_a_number(&heard, &cfg), stopped: false });
        let Some(live) = self.live.as_mut() else { return };
        // The words that led to the steps come right after them, and end nothing.
        let doing = live.doing.as_ref().map(|d| (d.heard.load(Ordering::SeqCst), d.came));
        let asked = doing.or(live.waiting.front().map(|call| (call.heard, call.came)));
        let new = person.voice.words_came(asked.map_or(0, |a| a.0), asked.map_or(now, |a| a.1), now);
        // Someone may say yes and press Allow at the same time. The words come after it.
        let only_a_yes = || glide_core::approval::spoken_answer(&heard) == Some(true);
        let new = new && !(asked.is_some_and(|a| person.voice.worded() <= a.0) && only_a_yes());
        if was_for_the_ai {
            live.memory.person_goes_on();
        }
        // An answer to a question ends nothing. A no counts, and a yes only shows what to press.
        if let Some(yes) = person.question.is_up().then(|| glide_core::approval::spoken_answer(&heard)).flatten() {
            live.memory.person(&heard);
            match yes {
                true => self.ui.tell(UiEvent::SaidYes),
                false => person.question.no(),
            }
            return;
        }
        if new || asked.is_none() {
            live.person_spoke();
        } else {
            live.begins_with_these_steps();
        }
        if new || live.doing.is_none() {
            live.to_open = asked_to_open(&heard, cfg.language.code(), cfg.allow_all).map(|name| (name, person.voice.worded()));
        }
        let opened = || asked_to_open(&heard, cfg.language.code(), cfg.allow_all).is_some_and(|name| person.has_opened_this(&name));
        let did_the_first = self.early.lock().unwrap().is_some() || opened();
        live.rest = if did_the_first && asked.is_none() { glide_core::commands::rest_to_do(&heard, cfg.language.code(), cfg.allow_all) } else { None };
        let mut goes_on = false;
        if !for_glide {
            live.memory.person(&heard);
            goes_on = live.is_asked_for_more();
        }
        // “Stopp” ends them at once, whatever comes after it. But what the AI has asked for since they
        // began to say it may be for the words, and come before them.
        if stops || (new && asked.is_some()) {
            live.throw_away_steps_if(|call| person.voice.are_newer(call.heard, call.came, now));
        }
        // A workflow that was started by voice ends, too.
        if let Some(task) = &self.task {
            if stops || matches!(task.kind, Kind::Local(times) if person.voice.times() > times) {
                task.over.store(true, Ordering::SeqCst);
            }
        }
        // The last words may come when the microphone is off. And the bar may still say that it stopped.
        if (live.doing.is_none() || new || goes_on) && !live.typed {
            let short = glide_core::approval::visible(&heard);
            self.ui.status(tf!("Heard: {short}", "Hörde: {short}"), WaveMode::Listening);
        }
        if for_glide || asked.is_some() {
            return;
        }
        self.begin_where_they_work().await;
        if let Some(live) = self.live.as_mut() {
            live.waits_for_an_answer();
        }
    }

    /// Nothing more came of what someone said. If it's for Glide itself, the AI has heard it
    /// too, and knows that it isn't for it.
    async fn sentence_is_over(&mut self) {
        let Some(mut said) = self.sentence.take() else { return };
        let words = said.words.trim().to_string();
        if !said.for_glide {
            if let Some(live) = self.live.as_mut().filter(|_| std::mem::take(&mut said.number)) {
                live.tell(&number_for_the_ai(&words));
            }
            // It may still go on.
            self.sentence = Some(said);
            return;
        }
        if said.stops() {
            self.sentence = Some(Sentence { for_glide: false, stopped: true, ..said });
            self.stop_the_job(&words, false).await;
            return;
        }
        if glide_core::workflow::only_by_typing(&words) {
            self.ui.tell(UiEvent::Error(t("Type that in the bar. Workflows are only saved and deleted by typing.", "Skriv det i rutan. Arbetsflöden sparas och tas bara bort genom att skriva.").into()));
            return;
        }
        if let Some(live) = self.live.as_mut() {
            live.memory.glide_did(&words);
        }
        if self.busy() {
            self.do_after_this(words);
        } else {
            self.do_locally(words);
        }
    }

    /// The AI is done with what someone asked for.
    fn request_is_done(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        live.request = None;
        live.used = Instant::now();
        if live.typed {
            if !self.desk.overlay.drawing_is_up(None) {
                self.desk.overlay.clear();
            }
            self.ui.ready();
        } else if self.mic.is_some() {
            self.shows_who_listens();
        }
    }

    /// End a written request that can't go on, and let the person decide.
    fn give_up(&mut self, why: String) {
        let request = self.live.as_mut().and_then(Live::take_request);
        self.rest();
        self.desk.overlay.clear();
        self.ui.tell(UiEvent::Error(why));
        if let Some(request) = request {
            let begun = self.desk.person.acted.load(Ordering::SeqCst);
            self.ui.tell(UiEvent::Unfinished { request, begun });
        }
        self.ui.ready();
    }

    /// The AI asks for steps. Those it got wrong go back to it at once, whole, and
    /// the others wait for their turn.
    async fn on_call(&mut self, id: String, steps: Result<Vec<Step>, String>, came: Instant) {
        self.turn.ai_asks_for_steps();
        let cfg = self.cfg.lock().await.clone();
        let voice = &self.desk.person.voice;
        let Some(live) = self.live.as_mut() else { return };
        live.text.is_over();
        live.replies();
        live.rest = None;
        // What they want instead may come before its words, and over music nobody can tell that they have
        // said anything. Then it waits for them (`start_next`).
        if live.was_stopped_before(voice.heard(came)) && !voice.may_get_words(came, Instant::now()) {
            if !live.is_told_of_the_stop(id, came) {
                self.stop_all().await;
            }
            return;
        }
        live.rounds += 1;
        if live.rounds > MAX_ROUNDS {
            if live.typed {
                self.give_up(tf!(
                    "Paused after {MAX_ROUNDS} rounds, before the AI said it was finished. Check how far it got, then press Continue.", "Pausad efter {MAX_ROUNDS} rundor, innan AI:n sa att den var klar. Se hur långt den kom och välj sedan Fortsätt."
                ));
            } else {
                live.answer(id, format!(
                    "Not done. Glide pauses after {MAX_ROUNDS} rounds. Tell the person how far you got and ask if you should go on."
                ));
            }
            return;
        }
        live.last.may_come_back(&self.desk);
        let same = |a: &[Step], b: &[Step]| {
            let key = |steps: &[Step]| serde_json::to_string(steps).unwrap_or_default();
            key(a) == key(b)
        };
        let (count, sees) = (self.screens.len(), live.looks_at());
        let steps = steps.and_then(|steps| on_their_screens(steps, live.sees_all.then_some(count), sees.filter(|_| count > 1)));
        let refusal = match &steps {
            // Steps the AI got wrong go back to it, whole, so it can correct them (RUN-2).
            Err(why) => Some(google::send_again(&[], why)),
            Ok(steps) => cant_be_used(steps, cfg.allow_all)
                .or_else(|| {
                    let old = live.is_for_old_words(came);
                    old.then(|| "Nothing was done: the user has written something new since. Read that first.".to_string())
                })
                .or_else(|| {
                    let doing = live.doing.iter().map(|d| &d.asked).chain(live.waiting.iter().map(|c| &c.steps));
                    let twice = doing.into_iter().any(|asked| same(asked, steps));
                    twice.then(|| "That is being done right now. Wait for the answer to the first call.".to_string())
                })
                .or_else(|| live.last.refuse(steps, voice.times(), came, Instant::now()))
                .or_else(|| live.scrolls_once_more(steps, voice.heard(came))),
        };
        // What was opened early is only waited for when the AI wants it too.
        if let Some(ActiveTaskHandle { kind: Kind::Early(app), over, .. }) = &self.task {
            let opens = steps.as_ref().ok().and_then(|steps| steps.first()).filter(|s| s.action == "open");
            if !opens.and_then(|s| s.text.as_deref()).is_some_and(|name| is_same_app(name, app)) {
                over.store(true, Ordering::SeqCst);
            }
        }
        match (steps, refusal) {
            (Ok(steps), None) => {
                // It may have said something and ended its turn before this, and still be at
                // it. Something that is refused, such as the last click once more, says
                // nothing about that.
                if live.typed && live.request.is_none() {
                    live.request = live.memory.last_request().map(str::to_string);
                }
                let call = Call { id, steps, came, heard: voice.heard(came), seen: live.saw(came, voice.last_ended(), self.desk.person.has_opened()) };
                live.waiting.push_back(call);
            }
            (_, why) => live.answer(id, why.unwrap_or_default()),
        }
    }

    /// Do the next steps that the AI has asked for, when nothing else is being done.
    async fn start_next(&mut self) {
        // Someone who has just said “stoppa” may go on with “musiken”, but nothing is done
        // before that.
        let for_glide = self.sentence.as_ref().is_some_and(|said| said.for_glide);
        if self.stopped() || self.busy() || for_glide || !self.later.is_empty() {
            return;
        }
        let Some(live) = self.live.as_mut().filter(|l| l.doing.is_none()) else { return };
        // After a stop, it may be for what they have just said. The words tell.
        let is_stopped = live.is_stopped();
        while let Some(call) = live.waiting.pop_front_if(|_| is_stopped) {
            if self.desk.person.voice.may_get_words(call.came, Instant::now()) {
                live.waiting.push_front(call);
                return;
            }
            // It was only a sound.
            live.rounds = live.waiting.len();
            if !live.is_told_of_the_stop(call.id, call.came) {
                self.stop_all().await;
                return;
            }
        }
        // The words that led to it may come just after it, and they tell whether it's the right app.
        const FOR_ITS_WORDS: Duration = Duration::from_millis(300);
        let opens = |call: &Call| call.steps.first().is_some_and(|s| s.action == "open") && call.came.elapsed() < FOR_ITS_WORDS;
        if live.waiting.front().is_some_and(opens) && self.desk.person.voice.unheard_since(Instant::now()).is_some() {
            return;
        }
        let (call, steps, look) = loop {
            let Some(call) = live.waiting.pop_front() else { return };
            if let Some(why) = live.is_for_what_went_wrong(&call) {
                live.answer(call.id, format!("Nothing was done: you sent this before you could know that {why}. Read the answer to the call before this one, and go on from that."));
                continue;
            }
            // It may have been asked for while the same thing was being done.
            live.last.may_come_back(&self.desk);
            if let Some(why) = live.last.refuse(&call.steps, call.heard, call.came, Instant::now()) {
                live.answer(call.id, why);
                continue;
            }
            let mut steps = call.steps.clone();
            // An AI that waits first hasn't seen anything more by then, so the place of the click after that is
            // still in the last picture that it had.
            let rest = steps.iter().position(|s| s.action != "wait").unwrap_or(0);
            let rest = &mut steps[rest..];
            // It waited while the click before it led to an enlarged picture, so it isn't
            // about that one.
            let doubt = live.doubt_about(&call);
            let too_early = doubt.as_ref().is_some_and(|doubt| call.came < doubt.at);
            // A closer look at one screen says nothing about another.
            let is_elsewhere = doubt.as_ref().is_some_and(|doubt| rest.first().is_some_and(|step| doubt.is_elsewhere(step)));
            if let Some(click) = rest.first().filter(|s| too_early && !is_elsewhere && crate::steps::clicks(&s.action)) {
                live.answer(call.id, format!("Nothing was done: you sent this before the enlarged picture. {}.", Doubt::explanation(click.screen)));
                continue;
            }
            let look = match doubt {
                None => live.meant_before(rest),
                Some(doubt) => match doubt.read(rest, Instant::now()) {
                    Ok(look) => look,
                    Err(why) => {
                        live.answer(call.id, why);
                        continue;
                    }
                },
            };
            // The enlarged picture is still the last one that it has seen after this.
            if let Some(why) = live.last.is_in_vain(&steps, call.heard) {
                live.answer(call.id, why);
                continue;
            }
            if !too_early && !is_elsewhere {
                live.doubt = None;
            }
            break (call, steps, look);
        };
        let over = Arc::new(AtomicBool::new(false));
        let heard = Arc::new(AtomicU64::new(call.heard));
        // When they have said something since, that may be about another app.
        let wants = first_to_open(&steps);
        let to_open = wants.as_ref().and_then(|_| live.to_open.clone());
        let is_told = |name: &String| {
            let mut told = live.told_of.iter().filter(|(of, _)| of == name);
            told.clone().count() >= GUESSES || told.any(|(_, wanted)| Some(wanted) == wants.as_ref())
        };
        let to_open = to_open.filter(|(name, times)| call.heard <= *times && !is_told(name)).map(|(name, _)| name);
        if wants.is_some() && to_open.is_none() {
            live.to_open = None;
        }
        live.doing = Some(Doing {
            id: call.id.clone(),
            asked: call.steps,
            came: call.came,
            heard: heard.clone(),
            over: over.clone(),
            taken_back: false,
            they_chose_a_screen: false,
            to_open: to_open.is_some().then(|| live.to_open.clone()).flatten(),
        });
        let too_soon = live.came_too_soon(call.came);
        let seen = call.seen.map(|(_, seen)| seen);
        let held_back = live.held_back.iter().map(|(held, _)| held.clone()).collect();
        let brought_on = live.brought_on.clone();
        let held = live.held(Instant::now());
        let early = self.early.lock().unwrap().take().filter(|(_, at)| *at < call.came && at.elapsed() < Self::DONE_LATELY).map(|(early, _)| early).unwrap_or_default();
        let stopped = Arc::new(AtomicBool::new(false));
        let group = Group { steps, origin: Origin::Model, over: over.clone(), seen, heard, look, held_back, too_soon, held, brought_on, to_open, early, early_target: None, stopped: stopped.clone() };
        let (desk, cfg, done) = (self.desk.clone(), self.cfg.lock().await.clone(), self.done_tx.clone());
        let sees_all = live.sees_all;
        self.occupy(Kind::Steps, over, stopped, async move {
            let work = tokio::task::spawn_blocking(move || {
                let mut outcome = desk.carry_out(&cfg, &group)?;
                let area = outcome.closer.as_ref().and_then(|(_, area)| *area);
                if sees_all {
                    // Wherever it has clicked, the person works where the window in use is.
                    outcome.screen = followed_now(&desk).1.unwrap_or(outcome.screen);
                }
                let view = View::take(&desk.pc, outcome.screen, sees_all, desk.window_in_use());
                Ok(Finished { view, closer: area.and_then(|area| Shown::closer(&desk.pc, area)), outcome })
            });
            let result = work.await.unwrap_or_else(|_| Err(broken()));
            let _ = done.send(Done { id: call.id, result });
        });
    }

    /// The steps are done, or as much of them as could be. The AI hears what really
    /// happened and sees the screen as it is now.
    async fn on_done(&mut self, done: Done) {
        // It ends right after this, and then the next one can begin.
        if let Some(task) = self.task.take() {
            let _ = task.join.await;
        }
        // Nothing leaves the PC after Stop.
        if self.stopped() {
            return;
        }
        let language = self.cfg.lock().await.language.code();
        let Some(live) = self.live.as_mut() else { return };
        let Some(doing) = live.doing.take() else { return };
        let Finished { outcome, view, closer } = match done.result {
            Ok(finished) => finished,
            Err(Ended::Stopped) => return,
            Err(Ended::Refused(why)) if live.typed => return self.give_up(why.shown().to_string()),
            Err(Ended::Refused(why)) if doing.taken_back => {
                // Whoever asked for them is gone, so nobody waits for an answer.
                self.ui.status(why.shown(), WaveMode::Listening);
                live.owe(format!("Before that, some steps were stopped: {} Don’t try them again unless the user asks for it.", why.english));
                self.must_go_on = false;
                return;
            }
            Err(Ended::Refused(why)) => {
                live.answer(done.id, format!("Blocked: {} Don’t try it again unless the user asks for it.", why.english));
                live.told = Some((Instant::now(), vec![Wrong::Refused]));
                if live.is_stopped() {
                    live.waits_no_more();
                    self.shows_who_listens();
                } else {
                    // Otherwise it looks as if nothing happened.
                    self.ui.status(why.shown(), WaveMode::Listening);
                }
                return;
            }
        };
        // The window it ended in decides from here on, unless they have chosen a screen since then. One that
        // has come up on another screen since then is still to be followed.
        self.ai_switched |= outcome.done.iter().any(|s| s.action == "switch_screen");
        let now = followed_now(&self.desk);
        if !doing.they_chose_a_screen {
            self.desk.screen.store(outcome.screen, Ordering::SeqCst);
            if now.1 == Some(outcome.screen) || outcome.done.last().is_some_and(|s| s.action == "switch_screen") {
                self.followed = now;
            }
        }
        // What the person has said since the AI asked may well be “once more”.
        // As it asked for them: Glide may have moved a place since then.
        let asked = &doing.asked[..outcome.done.len().min(doing.asked.len())];
        let heard = doing.heard.load(Ordering::SeqCst);
        // “Next” in the notes on one screen may show the next picture on another. That wasn't in vain.
        let changed_beside = view.as_ref().is_some_and(|view| live.changed_beside(view, outcome.used.last().copied()));
        let effect = if changed_beside { outcome.effect.and(Some(Effect::Something)) } else { outcome.effect };
        // Nobody sees on the screen that something has been copied, but it did lead to something.
        let effect = effect.filter(|_| outcome.copied != Some((true, outcome.done.len())));
        live.last.done(asked, effect, heard, Instant::now());
        live.last.count(&outcome.done, effect, heard);
        live.last.opened(outcome.window);
        live.last.switched(outcome.on);
        live.last.ended_before(doing.asked.get(outcome.done.len()).cloned());
        if let Some((worked, _)) = outcome.copied {
            live.last.copied(worked);
        }
        if !outcome.done.is_empty() {
            live.got_on();
        }
        if outcome.done.iter().any(|s| crate::steps::clicks(&s.action)) {
            live.brought_on.clear();
        }
        live.brought_on.extend(outcome.brought_on.clone());
        // Waiting changes nothing about what was held back.
        if outcome.done.iter().any(|s| s.action != "wait") {
            live.held_back.clear();
        }
        let is_grey = outcome.held_back.as_ref().is_some_and(|held| held.grey);
        live.held_back.extend(outcome.held_back.clone().zip(doing.asked.get(outcome.done.len()).cloned()));
        if outcome.on_grey {
            live.last.was_on_grey();
        }
        match outcome.told_of.clone().zip(first_to_open(&doing.asked)) {
            Some(told) => live.told_of.push(told),
            // Only the first thing that is opened is compared with what they asked for.
            None if doing.to_open.is_some() && live.to_open == doing.to_open => live.to_open = None,
            None => {}
        }
        let mut result = outcome.for_ai();
        live.memory.did(&result);
        if doing.taken_back {
            live.owe(format!("Before that, this was done: {result}"));
            if std::mem::take(&mut self.must_go_on) {
                self.go_on().await;
            }
            return;
        }
        if live.is_stopped() {
            // They didn't want what it led to, so no picture of that leaves the PC.
            live.answer(done.id, format!("{result} {}", Live::SAID_STOP));
            live.waits_no_more();
            return;
        }
        let mons = self.desk.pc.enum_monitors().len();
        if mons > 1 && !live.sees_all {
            result.push_str(&format!(" The picture shows screen {} of {mons}.", outcome.screen + 1));
        }
        // One that shows nothing new would only cost time and money. But a letter that was
        // written may be as thin as a cursor.
        let did_something = outcome.done.len() > usize::from(outcome.effect == Some(Effect::Nothing));
        // An AI that is told to look at the new one has to get it, also when only the corner with
        // the clock is new.
        let has_to_look = outcome.closer.as_ref().is_some_and(|(_, area)| area.is_none());
        let touched = if did_something || has_to_look { outcome.used.clone() } else { Vec::new() };
        if outcome.counted_off {
            // It saw this while they talked. But an AI that gets no picture now thinks that nothing was done.
            live.must_look_at(outcome.screen);
            let only_that = live.memory.last_request().is_some_and(|asked| glide_core::commands::only_scrolls(asked, language));
            if let Some(step) = outcome.done.last().filter(|_| only_that && outcome.done.iter().all(|s| s.action == "scroll")) {
                live.is_scrolled_already(step.dy.unwrap_or(600.0) > 0.0, heard);
            }
        }
        let view = view.map(|view| live.news(view, &touched));
        let enlarged = closer.is_some();
        if view.as_ref().is_some_and(|view| !view.is_news()) && !enlarged {
            result.push_str(if live.sees_all { " The last pictures still show how it looks." } else { " The last picture still shows how it looks." });
        }
        if enlarged {
            result.push_str(&format!(" {}.", Doubt::explanation(outcome.closer.as_ref().and_then(|(step, _)| step.screen))));
        }
        // The oldest part of a long conversation is forgotten, and that is what the
        // person asked for.
        if live.rounds.is_multiple_of(3) {
            if let Some(request) = live.memory.last_request() {
                result.push_str(&format!(" The user asked: “{request}”"));
            }
        }
        if outcome.failed && !live.typed {
            if let Some(why) = outcome.said.last() {
                self.ui.status(why.shown(), WaveMode::Listening);
            }
        }
        live.answer_and_show(done.id, result, view, closer);
        live.hold(&outcome);
        // From now on, and so after the picture of the whole screen that may have come with it.
        let now = Instant::now();
        let not_opened = outcome.failed && doing.asked.get(outcome.done.len()).is_some_and(|s| s.action == "open");
        let not_copied = outcome.copied.is_some_and(|(worked, _)| !worked);
        let not_clicked = outcome.closer.as_ref().map(|(step, _)| Wrong::NotClicked(step.screen));
        let wrong = [not_opened.then_some(Wrong::NotOpened), not_copied.then_some(Wrong::NotCopied), not_clicked, outcome.in_vain.then_some(Wrong::InVain)];
        live.told = Some((now, wrong.into_iter().flatten().collect()));
        if let Some((step, area)) = outcome.closer {
            let sent = doing.asked.get(outcome.done.len()).unwrap_or(&step);
            let sent = sent.x.zip(sent.y).or(step.x.zip(step.y)).unwrap_or((-1.0, -1.0));
            // Nobody doubts what is grey.
            live.doubt = (!is_grey).then_some(Doubt { step, sent, area: area.filter(|_| enlarged), at: now, told: false });
        }
        if live.typed {
            self.ui.status(t("Thinking…", "Tänker…"), WaveMode::Thinking);
        }
    }

    // ------------------------------------------------------------ the connection

    async fn on_closed(&mut self, why: String, again: bool) {
        // Nothing more comes of what they have just said to Glide itself, such as “stopp”.
        if self.sentence.as_ref().is_some_and(|said| said.for_glide) {
            self.sentence_is_over().await;
            if self.stopped() {
                return;
            }
        }
        let Some(live) = self.live.as_ref() else { return };
        // Nobody is waiting for a conversation that rests. But the last thing they said before they
        // turned off the microphone isn't done yet.
        let just_said = live.owes_an_answer() || self.desk.person.voice.unheard_since(Instant::now()).is_some();
        if live.typed && live.request.is_none() && live.doing.is_none() && !live.may_go_on() && !just_said {
            self.rest();
            return;
        }
        if again && live.was_ready && self.renew().await {
            return;
        }
        let request = self.live.as_mut().and_then(Live::take_request);
        self.rest();
        self.end_conversation();
        // It ended without the person asking for it, so say why.
        self.ui.tell(UiEvent::Error(why));
        if let Some(request) = request {
            let begun = self.desk.person.acted.load(Ordering::SeqCst);
            self.ui.tell(UiEvent::Unfinished { request, begun });
        }
        self.ui.ready();
    }

    /// Go on in a new conversation at once, with the settings as they are now.
    async fn begin_again(&mut self) {
        if self.live.as_ref().is_some_and(|live| live.typed && live.is_quiet(Instant::now())) {
            // The next request begins one.
            self.rest();
        } else if !self.renew().await {
            let why = t("The conversation ended when you changed what Glide shows. Start it again.", "Samtalet tog slut när du ändrade vad Glide visar. Börja om.");
            self.on_closed(why.to_string(), false).await;
        }
    }

    /// End a conversation, but know for a while what was said.
    fn rest(&mut self) {
        if let Some(live) = self.live.take() {
            self.memory = Some((live.memory.clone(), Instant::now()));
        }
        (self.leaving, self.must_go_on) = (None, false);
    }

    /// Go on in a new connection after the old one broke. The steps that are being
    /// done go on, too. Returns false when it has been tried too often.
    async fn renew(&mut self) -> bool {
        const PAUSES: [u64; 5] = [0, 0, 1000, 2000, 4000];
        self.mended.retain(|at| at.elapsed() < Duration::from_secs(60));
        let Some(pause) = PAUSES.get(self.mended.len()) else { return false };
        let cfg = self.cfg.lock().await.clone();
        let Ok(key) = cfg.ready_key() else { return false };
        let Some(mut old) = self.live.take() else { return false };
        self.mended.push_back(Instant::now());
        let opening = Opening {
            screens: Screens::new(&self.desk.pc.enum_monitors(), cfg.shows_all_screens()),
            pause: Duration::from_millis(*pause),
            ..Default::default()
        };
        let (mut live, events) = Live::begin(&cfg, &key, old.typed, old.memory.clone(), opening);
        // If it worked before, it's worth more than one try.
        live.was_ready = old.was_ready;
        // What the old one has said is all there will be of it.
        live.text.is_over();
        // Someone who is talking, or did while the line was down, doesn't have to say it again.
        let unheard = self.desk.person.voice.unheard_since(Instant::now());
        self.desk.person.voice.google_is_gone();
        if let Some(since) = unheard {
            live.hear_again(&old, since);
            if old.typed {
                live.sound_ends();
            }
        }
        let at_work = old.request.is_some() || old.doing.is_some() || !old.waiting.is_empty();
        let in_the_middle = !old.is_stopped() && (at_work || old.owes_an_answer() || old.is_talking() || old.may_go_on());
        live.was_stopped_in(&old);
        (live.request, live.rounds, live.used, live.begun) = (old.request.take(), old.rounds, old.used, old.begun);
        (live.last, live.brought_on) = (std::mem::take(&mut old.last), std::mem::take(&mut old.brought_on));
        (live.to_open, live.told_of) = (old.to_open.take(), std::mem::take(&mut old.told_of));
        live.takes_over_debts(&mut old);
        live.doing = old.doing.take();
        if let Some(doing) = &mut live.doing {
            // Google knows nothing of that call any more.
            doing.taken_back = true;
        }
        let doing = live.doing.is_some();
        (self.live, self.events, self.leaving, self.knows_old_settings) = (Some(live), events, None, false);
        self.turn.person_begins();
        self.must_go_on = in_the_middle && doing;
        if in_the_middle && !doing {
            self.go_on().await;
        } else if unheard.is_some() {
            // What they talk about, too.
            self.look(true).await;
        }
        true
    }

    /// Get the AI to go on with what it was doing before the connection was renewed.
    async fn go_on(&mut self) {
        let screen = self.follow().await;
        let view = self.view(screen).await;
        let Some(live) = self.live.as_mut() else { return };
        live.must_look_at(screen);
        let view = view.map(|view| live.news(view, &[]));
        let request = match (live.request.as_deref(), live.memory.last_request()) {
            // They have said something since they wrote it.
            (Some(wrote), Some(said)) if wrote != said => Some(format!("{wrote}”, and after that “{said}")),
            (wrote, said) => wrote.or(said).map(str::to_string),
        };
        // The AI had ended a turn, and may still be at it. If this doesn't lead to anything,
        // the person has to know.
        if live.typed && live.request.is_none() {
            live.request = live.memory.last_request().map(str::to_string);
        }
        live.is_asked_to_go_on(self.desk.person.voice.times());
        let words = match request {
            Some(request) => format!("The connection was renewed. Look at the screen, and go on with this if it isn’t done: “{request}”. Don’t repeat what is already done."),
            None => "The connection was renewed. Go on where you were.".to_string(),
        };
        live.write(&words, view);
        if live.typed {
            self.ui.status(t("Thinking…", "Tänker…"), WaveMode::Thinking);
        }
    }

    // ------------------------------------------------------------ the screen

    /// Look at the screen with the window the person works in. One that they switched to
    /// stays until they go to another window.
    async fn follow(&mut self) -> usize {
        let now = followed_now(&self.desk);
        if self.cfg.lock().await.follow_screen && now != self.followed {
            self.followed = now;
            if let Some(index) = now.1 {
                if self.desk.screen.swap(index, Ordering::SeqCst) != index {
                    self.ui.tell(UiEvent::MonitorsUpdated(self.desk.pc.enum_monitors(), index));
                }
            }
        }
        self.desk.screen.load(Ordering::SeqCst)
    }

    /// A new request is about the window in use, or the screen chosen in Settings,
    /// wherever the AI looked last. Returns whether that is another screen now.
    async fn begin_anew(&mut self) -> bool {
        let before = self.desk.screen.load(Ordering::SeqCst);
        let cfg = self.cfg.lock().await;
        if !cfg.follow_screen {
            self.desk.screen.store(cfg.screen_index, Ordering::SeqCst);
        } else if std::mem::take(&mut self.ai_switched) {
            self.followed = (0, None);
        }
        drop(cfg);
        self.follow().await != before
    }

    /// The same for someone who talks, as soon as they begin. The AI answers right after
    /// the last word, and has to have seen the screen by then.
    async fn begin_where_they_work(&mut self) {
        // A cough while the AI thinks about its next step isn't a new request.
        let at_rest = |live: &Live| !live.typed && live.doing.is_none() && live.waiting.is_empty() && !live.owes_an_answer();
        let free = self.live.as_ref().is_some_and(at_rest);
        if free && self.begin_anew().await {
            self.look(true).await;
        }
    }

    /// Whether the conversation has begun with all screens.
    fn sees_all(&self) -> bool {
        self.live.as_ref().is_some_and(|live| live.sees_all)
    }

    /// What the AI gets to see, for something that has to have it. `screen` is the one in use.
    async fn view(&self, screen: usize) -> Option<View> {
        let (desk, all) = (self.desk.clone(), self.sees_all());
        let take = move || View::take(&desk.pc, screen, all, desk.window_in_use());
        tokio::task::spawn_blocking(take).await.ok().flatten()
    }

    /// Look at what the AI gets to see, apart from the loop. One look at a time.
    async fn look(&mut self, even_if_same: bool) {
        self.look_at(even_if_same, self.sees_all());
    }

    /// The same at the screen in use, or at `all` of them.
    fn look_at(&mut self, even_if_same: bool, all: bool) {
        if self.looking.swap(true, Ordering::SeqCst) {
            self.look_again = Some(even_if_same || self.look_again == Some(true));
            return;
        }
        let screen = self.desk.screen.load(Ordering::SeqCst);
        let (looking, tell, desk) = (self.looking.clone(), self.look_tx.clone(), self.desk.clone());
        tokio::task::spawn_blocking(move || {
            let view = View::take(&desk.pc, screen, all, desk.window_in_use());
            looking.store(false, Ordering::SeqCst);
            if let Some(view) = view {
                let _ = tell.send((view, even_if_same));
            }
        });
    }

    /// `even_if_same` is about the screen in use. Of the others, only what is new goes.
    fn on_look(&mut self, view: View, even_if_same: bool) {
        // They may have hidden the others while it was taken, for the conversation before this one.
        let view = match view.screens.len() > 1 && !self.sees_all() {
            true => view.only(self.desk.screen.load(Ordering::SeqCst)),
            false => Some(view),
        };
        let (Some(live), Some(view)) = (self.live.as_mut(), view) else { return };
        if even_if_same {
            live.must_look_at(view.in_use);
        } else if live.doing.is_some() || live.was_stopped_before(self.desk.person.voice.times()) {
            // During steps, the picture that comes with the answer is the one that counts. And one from
            // when they began to say “stopp” is about nothing any more.
            return;
        }
        let news = live.news(view, &[]);
        if news.is_news() {
            live.show(news, self.note.take());
        }
    }

    async fn on_tick(&mut self) {
        let before = self.followed.0;
        self.follow().await;
        let screens = self.desk.pc.enum_monitors();
        if screens != self.screens {
            // The AI is told about them when a conversation begins. A bar along the edge of one is
            // nothing to it.
            if self.live.is_some() && Screens::new(&screens, false) != Screens::new(&self.screens, false) {
                self.leaving = Some(Instant::now() + Duration::from_secs(60));
                self.knows_old_settings = true;
            }
            self.screens = screens.clone();
            self.ui.tell(UiEvent::MonitorsUpdated(screens, self.desk.screen.load(Ordering::SeqCst)));
        }
        let window = self.followed.0;
        self.mend_sound().await;
        if self.may_come_told && !self.may_come() {
            self.may_come_told = false;
            if !self.busy() && self.live.as_ref().is_some_and(|live| live.typed && live.request.is_none()) {
                self.ui.ready();
            }
        }
        let Some(live) = self.live.as_mut() else { return };
        if live.rests_too_long() {
            self.rest();
            return;
        }
        if window != before {
            self.desk.wake();
        }
        let now = Instant::now();
        let since = self.desk.person.voice.talks_since(now);
        let someone_talks = since.is_some();
        // The AI may say a few words before its next step. A cough just after that isn't a new
        // request, but a sentence is.
        let sure = since.is_some_and(|since| !live.is_between_turns(since) || self.desk.person.voice.is_a_sentence(now));
        let begins = sure && !self.someone_talked;
        self.someone_talked = someone_talks && (self.someone_talked || begins);
        if begins {
            self.begin_where_they_work().await;
        }
        let Some(live) = self.live.as_mut() else { return };
        let gone = live.hears_nothing(now, self.desk.person.voice.only_a_sound());
        if (gone || live.fell_silent(now)) && !someone_talks && !live.nudge(gone, self.desk.person.voice.times()) {
            if gone && live.typed {
                self.give_up(google::no_answer().to_string());
                return;
            }
            // What was asked for aloud may well be done, and it's quick to say again.
            let unanswered = live.request.take().filter(|_| gone);
            live.waits_no_more();
            self.request_is_done();
            if let Some(request) = unanswered {
                self.ui.tell(UiEvent::Error(google::no_answer().to_string()));
                let begun = self.desk.person.acted.load(Ordering::SeqCst);
                self.ui.tell(UiEvent::Unfinished { request, begun });
            }
        }
        let Some(live) = self.live.as_mut() else { return };
        // While the person is asked something or steps take long, Google hears nothing.
        let alive = live.needs_a_sign_of_life();
        let idle = live.doing.is_none() && live.waiting.is_empty();
        // A picture could cut the AI off while it talks. A sentence does that anyway, but a cough
        // mustn't.
        let voice = &self.desk.person.voice;
        let may_cut_off = self.turn.ai_is_heard() && !voice.is_a_sentence(now);
        let is_over = live.was_stopped_before(voice.times());
        // The one from when it has been scrolled comes in a moment.
        let scrolls = matches!(&self.task, Some(task) if matches!(task.kind, Kind::EarlyStep) && task.running.load(Ordering::SeqCst));
        let due = !may_cut_off && !is_over && !scrolls && voice.talking_since().is_some_and(|began| live.may_need_a_picture(began));
        let typed = live.typed;
        if let Some(until) = self.leaving {
            /// So long before Google hangs up, it's done whatever is going on.
            const LAST_MOMENT: Duration = Duration::from_secs(5);
            let quiet = live.is_quiet(now) && !someone_talks;
            if typed && quiet {
                // The next request begins a new one.
                self.rest();
                return;
            }
            if quiet || now + LAST_MOMENT >= until {
                self.renew().await;
                return;
            }
        }
        if alive {
            self.look_at(true, false);
        } else if !typed && idle && due {
            self.look(false).await;
        }
    }

    /// A headset that goes back in its case takes the microphone with it. Use the one
    /// that Windows uses now.
    async fn mend_sound(&mut self) {
        // The microphone has to learn how the new speaker sounds, or Glide hears itself.
        let new_speaker = self.player.as_ref().is_some_and(AudioPlayer::is_lost);
        if new_speaker {
            self.player = AudioPlayer::start(self.level.clone()).ok();
        }
        if !self.mic.as_ref().is_some_and(|mic| new_speaker || mic.is_lost()) {
            return;
        }
        if let Some(m) = self.mic.take() {
            m.stop_and_discard();
        }
        let cfg = self.cfg.lock().await.clone();
        let test = self.mic_test;
        if let Ok(mic) = self.listen(&cfg, test) {
            self.mic = Some(mic);
            return;
        }
        self.mute();
        self.ui.tell(UiEvent::Error(t("The microphone disappeared. Connect it and press the microphone again.", "Mikrofonen försvann. Anslut den och tryck på mikrofonen igen.").into()));
    }
}

/// Click the only thing that someone can mean by a name, while they still talk. Everything that may do more than show
/// something else is left to the AI and to the questions, and so is what can be on or off. Nobody is told when it
/// isn't done: the AI does it a moment later.
async fn click_early(desk: &Desk, cfg: &AppConfig, said: String, screen: usize, over: Arc<AtomicBool>, stopped: Arc<AtomicBool>) -> Option<EarlyClick> {
    if cfg.review == crate::config::ReviewMode::All {
        return None;
    }
    let mon = desk.pc.enum_monitors().get(screen).copied()?;
    let window = desk.window_in_use();
    let found = desk.uia.lock().await.only_one(&said, window, f64::from(desk.pc.monitor_scale(mon))).await?;
    let is_plain = found.how == crate::servers::How::Name && !found.grey && found.on.is_none();
    let (x, y) = crate::steps::screen_px_to_norm(mon, found.x, found.y)?;
    if !is_plain || !glide_core::controls::only_shows(&found.name) || !glide_core::controls::only_shows(&said) {
        return None;
    }
    if desk.pc.window_at(found.x, found.y) != window {
        return None;
    }
    let patch = desk.pc.patch_at(found.x, found.y);
    let early_target = Some(crate::steps::EarlyTarget {
        screen,
        window,
        name: found.name.clone(),
        at: (found.x, found.y),
        patch,
    });
    let step = Step { action: "click".into(), target: Some(glide_core::controls::clean_name(&found.name)), x: Some(x), y: Some(y), effect: Some("none".into()), ..Default::default() };
    let outcome = carry_out(desk, cfg, Group { over, stopped, early_target, ..Group::of(Origin::Early, vec![step]) }).await.ok()?;
    let changed = outcome.effect != Some(Effect::Nothing);
    (!outcome.done.is_empty()).then_some(EarlyClick { said, name: found.name, screen, changed })
}

/// The window the person works in, and its screen.
fn followed_now(desk: &Desk) -> (u64, Option<usize>) {
    let window = desk.window_in_use();
    (window, crate::steps::screen_of(&desk.pc, window))
}

async fn hide_numbers(numbers: &Mutex<NumberOverlayState>, desk: &Desk) {
    {
        let mut st = numbers.lock().await;
        st.active = false;
        st.targets.clear();
        st.mon = None;
    }
    desk.overlay.clear();
    desk.ui.tell(UiEvent::NumbersActive(0));
}

/// Numbers on the buttons of the window in use. Returns what to tell the person.
async fn show_numbers(cfg: &AppConfig, numbers: &Arc<Mutex<NumberOverlayState>>, desk: &Desk, over: &AtomicBool) -> Result<String, String> {
    let (pc, window) = (desk.pc.clone(), desk.window_in_use());
    // Glide's own bar may be in front.
    if window != 0 && !pc.in_front(window) {
        let pc = pc.clone();
        let _ = tokio::task::spawn_blocking(move || pc.bring_forward(window, &|| false)).await;
    }
    let mons = pc.enum_monitors();
    let Some(mon) = pc.monitor_for_window(window)
        .filter(|_| cfg.follow_screen)
        .or_else(|| mons.get(desk.screen.load(Ordering::SeqCst)).copied())
        .or_else(|| mons.first().copied()) else {
        return Err(t("No display found.", "Hittade ingen skärm.").to_string());
    };

    let (_, items) = desk.uia.lock().await.list_controls(mon, None).await?;
    // That takes a while in some apps, and they may have said stop.
    if over.load(Ordering::SeqCst) || desk.cancel.load(Ordering::SeqCst) {
        return Ok(t("Stopped. No numbers are shown.", "Stoppat. Inga nummer visas.").to_string());
    }
    if items.is_empty() {
        return Err(t("No interactive controls found in the active window.", "Hittade inga knappar i fönstret.").to_string());
    }

    let layout_inputs: Vec<LayoutInput> = items
        .iter()
        .enumerate()
        .map(|(i, c)| LayoutInput {
            orig_index: i,
            left: c.left,
            top: c.top,
            w: c.w,
            h: c.h,
            x: c.x,
            y: c.y,
            is_button: c.role == "button",
        })
        .collect();

    let (points, indices) = glide_core::controls::layout_numbers(
        &layout_inputs,
        mon.width as f64,
        mon.height as f64,
        false,
    );

    if indices.is_empty() {
        return Err(t("Could not place non-overlapping number badges on this window.", "Numren får inte plats i det här fönstret.").to_string());
    }

    let mut badges = Vec::with_capacity(indices.len());
    let mut targets = Vec::with_capacity(indices.len());
    for (slot, ((px, py), orig_idx)) in points.into_iter().zip(indices).enumerate() {
        badges.push(NumberBadge {
            index: slot + 1,
            px,
            py,
        });
        targets.push(items[orig_idx].clone());
    }

    let count = badges.len();
    let shown = Instant::now();
    {
        let mut st = numbers.lock().await;
        st.active = true;
        st.targets = targets;
        st.mon = Some(mon);
        st.window = window;
        st.shown = Some(shown);
    }
    desk.overlay.show(mon, badges, Vec::new(), false);
    desk.ui.tell(UiEvent::NumbersActive(count));
    // Take them away when their time is up or another window comes forward.
    let (numbers, desk) = (numbers.clone(), desk.clone());
    tokio::spawn(async move {
        while numbers_hold(shown.elapsed(), window, desk.window_in_use()) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let same = {
            let st = numbers.lock().await;
            st.active && st.shown == Some(shown)
        };
        if same {
            hide_numbers(&numbers, &desk).await;
        }
    });
    Ok(tf!("Showing {count} numbered controls. Say or type “click <n>” / “klicka <n>”.", "Visar {count} nummer. Säg eller skriv till exempel ”klicka 3”."))
}

/// Words that Glide acts on itself even when someone says them to the AI. “Klicka på 3”
/// is one while there are numbers on the screen, and otherwise about a page or a key.
fn for_glide_itself(words: &str, numbers: Numbers, cfg: &AppConfig) -> bool {
    match glide_core::numbers_cmd::number_command(words, numbers == Numbers::Shown, cfg.language.code()) {
        // An AI would look for something else with that number on it.
        Some(NumberCmd::Index(n)) => numbers == Numbers::Shown || (numbers == Numbers::JustGone && n > 0),
        Some(_) => true,
        None => glide_core::workflow::is_workflow(words),
    }
}

/// The AI leaves such words alone, and can't see whether there are numbers.
fn number_for_the_ai(words: &str) -> String {
    format!("Glide shows no numbers now, so “{words}” is for you. Find it on the screen.")
}

/// “Klicka på 3”, when Glide shows no numbers.
fn is_a_number(words: &str, cfg: &AppConfig) -> bool {
    matches!(glide_core::numbers_cmd::number_command(words, false, cfg.language.code()), Some(NumberCmd::Index(_)))
}

fn is_self_check(words: &str) -> bool {
    matches!(
        words.trim().to_lowercase().as_str(),
        "check my computer" | "kolla min dator" | "diagnostics" | "status"
    )
}

/// The self-check, numbers, workflows and built-in commands. Everything else is for
/// the AI, and so is “open the first result”: only something that surely can be
/// opened by its name is opened without it. Blocks when the list of apps is old.
fn needs_no_ai(words: &str, numbers: Numbers, cfg: &AppConfig, has_ai: bool) -> bool {
    if is_self_check(words) || for_glide_itself(words, numbers, cfg) || (!has_ai && is_a_number(words, cfg)) {
        return true;
    }
    match glide_core::commands::parse_local_with_options(words, cfg.language.code(), cfg.allow_all) {
        Some(StepOut::Open(name)) => !has_ai || glide_core::open::surely_opens(&name, cfg.allow_all),
        // “Skriv ett mejl till Johan” isn't about those very words.
        Some(StepOut::Type(text)) => !has_ai || in_quotes(&text).is_some() || words.trim_start().to_lowercase().starts_with("type "),
        other => other.is_some(),
    }
}

/// Whether the AI may get to know that someone asked Glide itself for this. What they have
/// Glide type has never left the PC, and neither have their workflows.
fn the_ai_may_know(words: &str, numbers: Numbers, cfg: &AppConfig) -> bool {
    if is_self_check(words) || for_glide_itself(words, numbers, cfg) {
        return false;
    }
    let command = glide_core::commands::parse_local_with_options(words, cfg.language.code(), cfg.allow_all);
    !matches!(command, None | Some(StepOut::Type(_) | StepOut::Label(_)))
}

/// What stands in quotation marks, when that is all there is.
fn in_quotes(text: &str) -> Option<&str> {
    let marks = ['"', '”', '“', '„', '»', '«'];
    let inside = text.trim().strip_prefix(marks)?.strip_suffix(marks)?;
    (!inside.is_empty() && !inside.contains(marks)).then_some(inside)
}

/// What someone asked for that needs no AI.
struct Local {
    cfg: Arc<Mutex<AppConfig>>,
    desk: Desk,
    workflows: Arc<Mutex<WorkflowStore>>,
    numbers: Arc<Mutex<NumberOverlayState>>,
    over: Arc<AtomicBool>,
}

impl Local {
    /// Do what `needs_no_ai` found.
    async fn carry_out(self, words: String) {
        let ui = &self.desk.ui;
        ui.tell(UiEvent::ReplyReset);
        self.desk.overlay.clear_drawing(None);
        let cfg = self.cfg.lock().await.clone();
        let numbers_on = self.numbers.lock().await.active;
        let number = glide_core::numbers_cmd::number_command(&words, numbers_on, cfg.language.code());
        let result = if is_self_check(&words) {
            Ok(run_diagnostics(&self.cfg, &self.desk.uia).await)
        } else if let Some(command) = number {
            self.number(command, &cfg).await
        } else if glide_core::workflow::is_workflow(&words) {
            self.workflow(&words, &cfg).await
        } else {
            let command = glide_core::commands::parse_local_with_options(&words, cfg.language.code(), cfg.allow_all);
            let command = match command {
                Some(StepOut::Type(text)) => StepOut::Type(in_quotes(&text).map_or(text.clone(), str::to_string)),
                Some(command) => command,
                None => return ui.ready(),
            };
            self.built_in(step_out_to_step(command), &cfg, &words).await
        };
        match result {
            Ok(text) => ui.tell(UiEvent::ReplyComplete(text)),
            Err(why) => ui.tell(UiEvent::Error(why)),
        }
        ui.ready();
    }

    /// Carry steps out and put what came of it in words for the person.
    async fn steps(&self, origin: Origin, steps: Vec<Step>, cfg: &AppConfig) -> Result<Outcome, String> {
        let group = Group { over: self.over.clone(), ..Group::of(origin, steps) };
        match carry_out(&self.desk, cfg, group).await {
            Ok(outcome) if outcome.failed => Err(outcome.shown()),
            Ok(outcome) => Ok(outcome),
            Err(Ended::Stopped) => Err(t("Stopped by user.", "Stoppat.").to_string()),
            Err(Ended::Refused(why)) => Err(why.shown().to_string()),
        }
    }

    async fn built_in(&self, step: Step, cfg: &AppConfig, words: &str) -> Result<String, String> {
        let switches = step.action == "switch_screen";
        let result = self.steps(Origin::LocalCommand, vec![step], cfg).await;
        match &result {
            Ok(outcome) => {
                self.desk.screen.store(outcome.screen, Ordering::SeqCst);
                if switches {
                    // As good as choosing it in Settings, until Glide is closed.
                    self.cfg.lock().await.screen_index = outcome.screen;
                }
            }
            Err(_) if !self.desk.cancel.load(Ordering::SeqCst) => {
                self.desk.ui.tell(UiEvent::Unfinished { request: words.to_string(), begun: false });
            }
            Err(_) => {}
        }
        result.map(|outcome| outcome.shown())
    }

    async fn number(&self, command: NumberCmd, cfg: &AppConfig) -> Result<String, String> {
        let number = match command {
            NumberCmd::Show => return show_numbers(cfg, &self.numbers, &self.desk, &self.over).await,
            NumberCmd::Hide => {
                hide_numbers(&self.numbers, &self.desk).await;
                return Ok(t("Hid numbered controls.", "Numren är borta.").to_string());
            }
            NumberCmd::Index(number) => number,
        };
        let target = {
            let st = self.numbers.lock().await;
            let window = self.desk.window_in_use();
            let hold = st.shown.is_some_and(|at| numbers_hold(at.elapsed(), st.window, window));
            let index = usize::try_from(number - 1).ok().filter(|_| st.active && hold);
            index.and_then(|i| st.targets.get(i).cloned()).map(|control| (control, st.mon))
        };
        // A number is used once (NUM-2).
        hide_numbers(&self.numbers, &self.desk).await;
        let Some((control, mon)) = target else {
            return Err(t("Say “show numbers” / “visa nummer” first, then pick a visible number.", "Säg ”visa nummer” först och välj sedan ett nummer som syns.").to_string());
        };
        let step = Step {
            action: "click".into(),
            x: Some(control.x.clamp(0.0, 1000.0)),
            y: Some(control.y.clamp(0.0, 1000.0)),
            effect: Some("none".into()),
            ..Default::default()
        };
        if let Some(mon) = mon {
            self.desk.screen.store(mon.index, Ordering::SeqCst);
        }
        self.steps(Origin::NumberedClick, vec![step], cfg).await.map(|outcome| {
            if outcome.done.is_empty() {
                return outcome.shown();
            }
            let name = if control.name.is_empty() { &control.role } else { &control.name };
            tf!("Clicked #{number} ({name})", "Klickade på {number} ({name})")
        })
    }

    async fn workflow(&self, words: &str, cfg: &AppConfig) -> Result<String, String> {
        use glide_core::workflow::{gaps, workflow_command, WorkflowCmd};
        let not_found = |name: &str| tf!("Workflow “{name}” not found. Type `list workflows` to see them.", "Arbetsflödet ”{name}” finns inte. Skriv `list workflows` för att se dem.");
        match workflow_command(words) {
            WorkflowCmd::List => {
                let s = self.workflows.lock().await;
                if s.items.is_empty() {
                    return Ok(t("No saved workflows yet.", "Inga sparade arbetsflöden än.").to_string());
                }
                let names: Vec<&str> = s.items.keys().map(String::as_str).collect();
                Ok(tf!("Saved workflows: {}", "Sparade arbetsflöden: {}", names.join(", ")))
            }
            WorkflowCmd::Save(name, commands) => {
                let steps = workflow_steps(&commands, cfg)?;
                let gap = steps.iter().find_map(|s| gaps(s.text.as_deref()?).pop());
                let mut s = self.workflows.lock().await;
                let before = s.items.insert(name.clone(), steps);
                if let Err(e) = s.save() {
                    match before {
                        Some(old) => s.items.insert(name, old),
                        None => s.items.remove(&name),
                    };
                    return Err(tf!("The workflow couldn’t be saved: {e}", "Arbetsflödet kunde inte sparas: {e}"));
                }
                let with = gap.map(|g| tf!(" with …` and put your {g} at the end", " with …` och skriv det som ska in i {g} sist")).unwrap_or("`".into());
                Ok(tf!("Saved. Run it with `run workflow {name}{with}.", "Sparat. Kör det med `run workflow {name}{with}."))
            }
            WorkflowCmd::Delete(name) => {
                let mut s = self.workflows.lock().await;
                let Some(old) = s.items.remove(&name) else {
                    return Err(not_found(&name));
                };
                if let Err(e) = s.save() {
                    s.items.insert(name, old);
                    return Err(tf!("The workflow couldn’t be deleted: {e}", "Arbetsflödet kunde inte tas bort: {e}"));
                }
                Ok(tf!("Deleted workflow “{name}”.", "Tog bort arbetsflödet ”{name}”."))
            }
            WorkflowCmd::Run(name, value) => {
                let Some(steps) = self.workflows.lock().await.items.get(&name).cloned() else {
                    return Err(not_found(&name));
                };
                let steps = fill_workflow(&name, steps, value.as_deref())?;
                self.steps(Origin::Workflow, steps, cfg).await.map(|outcome| outcome.shown())
            }
            WorkflowCmd::Unclear(why) => Err(why.to_string()),
        }
    }
}

fn step_out_to_step(s: StepOut) -> Step {
    match s {
        StepOut::Press(t) => Step {
            action: "press".into(),
            text: Some(t),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::Scroll(dy) => Step {
            action: "scroll".into(),
            dy: Some(dy as f64),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::Type(t) => Step {
            action: "type".into(),
            text: Some(t),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::Label(t) => Step {
            action: "label".into(),
            text: Some(t),
            x: Some(500.0),
            y: Some(400.0),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::Open(t) => Step {
            action: "open".into(),
            text: Some(t),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::Click => Step {
            action: "click".into(),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::RightClick => Step {
            action: "right_click".into(),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::DoubleClick => Step {
            action: "double_click".into(),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::CopyFullScreen => Step {
            action: "copy_region".into(),
            x: Some(0.0),
            y: Some(0.0),
            w: Some(1000.0),
            h: Some(1000.0),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::SwitchScreenNext => Step {
            action: "switch_screen".into(),
            text: Some("next".into()),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::SwitchScreenNum(n) => Step {
            action: "switch_screen".into(),
            screen: Some(n),
            effect: Some("none".into()),
            ..Default::default()
        },
        StepOut::Record(sec) => Step {
            action: "record".into(),
            seconds: Some(sec),
            effect: Some("none".into()),
            ..Default::default()
        },
    }
}

/// Turn the commands of a new workflow into steps. All of them must be
/// built-in commands, and only typed text can have a gap.
fn workflow_steps(commands: &[String], cfg: &AppConfig) -> Result<Vec<Step>, String> {
    use glide_core::workflow::{fill_gaps, gaps};
    let mut steps = Vec::with_capacity(commands.len());
    let mut names: Vec<String> = Vec::new();
    for command in commands {
        let shown = glide_core::approval::visible(command);
        let step = if matches!(command.trim().to_lowercase().as_str(), "wait" | "vänta") {
            Step { action: "wait".into(), effect: Some("none".into()), ..Default::default() }
        } else {
            glide_core::commands::parse_local_with_options(command, cfg.language.code(), cfg.allow_all)
                .map(step_out_to_step)
                .ok_or_else(|| tf!("“{shown}” isn’t a built-in command, so nothing was saved.", "”{shown}” är inget inbyggt kommando, så inget sparades."))?
        };
        match step.action.as_str() {
            "record" => return Err(no_recording().shown().to_string()),
            // It would click wherever the mouse happens to be.
            "click" | "double_click" | "right_click" => {
                return Err(tf!("A workflow can’t include “{shown}”. Nothing was saved.", "Ett arbetsflöde kan inte innehålla ”{shown}”. Inget sparades."));
            }
            _ => {}
        }
        for gap in gaps(command) {
            if step.action != "type" {
                return Err(t("Only a `type` command can have a gap. Nothing was saved.", "Bara ett `skriv`-kommando kan ha en lucka. Inget sparades.").to_string());
            }
            if !names.contains(&gap) {
                names.push(gap);
            }
        }
        steps.push(step);
    }
    if names.len() > 1 {
        return Err(t("A workflow can have one gap, such as {{query}}. You can use it several times. Nothing was saved.", "Ett arbetsflöde kan ha en lucka, till exempel {{query}}. Den kan användas flera gånger. Inget sparades.").to_string());
    }
    let mut filled: Vec<Step> = steps.clone();
    for s in &mut filled {
        s.text = s.text.as_deref().map(|t| fill_gaps(t, "x"));
    }
    glide_core::validate::validate_steps_with_options(&mut filled, false, cfg.allow_all)
        .map_err(|e| tf!("{e}. Nothing was saved.", "{e}. Inget sparades."))?;
    Ok(steps)
}

fn fill_workflow(name: &str, mut steps: Vec<Step>, value: Option<&str>) -> Result<Vec<Step>, String> {
    use glide_core::workflow::{fill_gaps, gaps};
    let gap = steps.iter().find_map(|s| gaps(s.text.as_deref()?).pop());
    match (gap, value) {
        (Some(gap), None) => Err(tf!("Say what goes in “{gap}”: `run workflow {name} with …`.", "Säg vad som ska in i ”{gap}”: `run workflow {name} with …`.")),
        (None, Some(_)) => Err(tf!("“{name}” has no gap to fill in. Use `run workflow {name}`.", "”{name}” har ingen lucka att fylla i. Använd `run workflow {name}`.")),
        (Some(_), Some(v)) if v.chars().any(char::is_control) => {
            Err(t("Fill in one line of plain text.", "Fyll i en rad vanlig text.").to_string())
        }
        (Some(_), Some(v)) => {
            for s in steps.iter_mut().filter(|s| s.action == "type") {
                s.text = s.text.as_deref().map(|t| fill_gaps(t, v));
            }
            Ok(steps)
        }
        (None, None) => Ok(steps),
    }
}

pub async fn run_diagnostics(
    cfg_arc: &Arc<Mutex<AppConfig>>,
    uia: &Arc<Mutex<UiaClient>>,
) -> String {
    let cfg = cfg_arc.lock().await.clone();
    let mons = glide_core::system::enum_monitors();
    let dpapi_ok = glide_core::system::dpapi_encrypt("check")
        .and_then(|c| glide_core::system::dpapi_decrypt(&c))
        .map(|p| p == "check")
        .unwrap_or(false);
    let capture_ok = mons
        .first()
        .and_then(|&m| glide_core::system::capture_monitor_jpeg(m, 65).ok())
        .is_some();
    let uia_ok = if let Some(&m) = mons.first() {
        uia.lock().await.focus_snapshot(m).await.is_ok()
    } else {
        false
    };
    let whisper_ok = WhisperManager::is_bundled();
    let mics = crate::audio_io::list_input_devices().len();

    tf!(
        "Glide {}\n\
         • Displays: {} ({})\n\
         • Pictures of the screen: {}\n\
         • Key encryption (DPAPI): {}\n\
         • Reading buttons (glide-uia.exe): {}\n\
         • Microphones: {}\n\
         • Local speech (Whisper): {}\n\
         • Google Gemini Live, key saved: {}",
        "Glide {}\n\
         • Skärmar: {} ({})\n\
         • Bilder av skärmen: {}\n\
         • Kryptering av nycklar (DPAPI): {}\n\
         • Läsa knappar (glide-uia.exe): {}\n\
         • Mikrofoner: {}\n\
         • Lokalt tal (Whisper): {}\n\
         • Google Gemini Live, nyckel sparad: {}",
        env!("CARGO_PKG_VERSION"),
        mons.len(),
        mons.iter()
            .map(|m| format!("{}×{}", m.width, m.height))
            .collect::<Vec<_>>()
            .join(", "),
        if capture_ok { "OK" } else { t("Failed", "Misslyckades") },
        if dpapi_ok { "OK" } else { t("Failed", "Misslyckades") },
        if uia_ok { "OK" } else { t("Not found", "Hittades inte") },
        mics,
        if whisper_ok { t("Bundled", "Finns med") } else { t("Missing", "Saknas") },
        if cfg.api_key().is_some() { t("Yes", "Ja") } else { t("No", "Nej") }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_ai_gets_help_with_opening_only() {
        let app = |words: &str| app_for_live(words, "sv", false);
        assert_eq!(app("Öppna Notepad och skriv").as_deref(), Some("notepad"));
        assert_eq!(app("Öppna Anteknningar och skönt").as_deref(), Some("notepad"));
        assert_eq!(app("Kan du starta Notepad och skriv").as_deref(), Some("notepad"));
        for wait in [
            // The live AI does this too, and twice would be wrong.
            "Skrolla ner och klicka",
            "Byt skärm och öppna Notepad",
            "Öppna en ny flik och gå till",
            // Not finished, or not something Glide knows.
            "Öppna Notepad",
            "Öppna Notepad, klick, verktiget.",
            "Öppna dörren och gå ut",
            "Starta om datorn och logga in",
            "Öppna powershell och",
            "Berätta hur man öppnar Notepad och",
        ] {
            assert_eq!(app(wait), None, "{wait}");
        }
    }

    /// Whisper sometimes gives back its hint, word for word, when it hears someone cough.
    #[test]
    fn a_cough_opens_nothing() {
        for lang in ["sv", "en"] {
            assert_eq!(app_for_live(early_hint(lang), lang, false), None, "nobody has said anything ({lang})");
        }
    }

    /// The person means a note that is on the screen.
    #[test]
    fn a_note_on_the_screen_is_not_notepad() {
        for words in ["Öppna anteckningen och läs upp den", "Öppna nedladdningen och se om den är klar"] {
            assert_eq!(app_for_live(words, "sv", false), None, "{words}");
        }
    }

    /// The person's language is Swedish, but the AI hears English and which step it was.
    #[test]
    fn the_ai_hears_which_step_is_wrong() {
        let step = |action: &str, x: f64| Step { action: action.into(), x: Some(x), y: Some(5.0), effect: Some("none".into()), ..Default::default() };
        assert_eq!(cant_be_used(&[step("click", 1.0)], false), None);
        let why = cant_be_used(&[step("click", 1.0), step("click", 1200.0)], false).unwrap();
        assert!(why.contains("Nothing was done") && why.contains("Step 2 (`click`): `x` and `y` must both be given"), "{why}");
        let why = cant_be_used(&vec![step("click", 1.0); 9], false).unwrap();
        assert!(why.contains("1 to 8 steps") && !why.contains("Step 1"), "{why}");
        let shell = Step { text: Some("powershell".into()), ..step("open", 1.0) };
        assert!(cant_be_used(std::slice::from_ref(&shell), false).unwrap().contains("no shells"));
        assert_eq!(cant_be_used(&[shell], true), None);
    }

    #[test]
    fn numbers_last_20_seconds_in_one_window() {
        let secs = std::time::Duration::from_secs;
        assert!(numbers_hold(secs(19), 5, 5));
        assert!(!numbers_hold(secs(20), 5, 5));
        assert!(!numbers_hold(secs(1), 5, 6));
    }

    #[test]
    fn a_workflow_is_checked_when_saved_and_filled_with_plain_text() {
        let cfg = AppConfig::default();
        let steps = |c: &[&str]| {
            workflow_steps(&c.iter().map(|x| x.to_string()).collect::<Vec<_>>(), &cfg)
        };
        let find = steps(&["find on page", "type {{query}}", "wait"]).unwrap();
        let actions: Vec<&str> = find.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(actions, ["press", "type", "wait"]);
        let filled = fill_workflow("find-text", find.clone(), Some("Ferry & press enter")).unwrap();
        assert_eq!(filled[1].text.as_deref(), Some("Ferry & press enter"));
        assert_eq!(filled.len(), 3, "what is filled in never becomes a command");
        assert!(fill_workflow("find-text", find.clone(), None).is_err());
        assert!(fill_workflow("find-text", find, Some("a\nb")).is_err());
        let plain = steps(&["öppna anteckningar", "skriv Hej"]).unwrap();
        assert!(fill_workflow("hej", plain.clone(), Some("x")).is_err());
        assert_eq!(fill_workflow("hej", plain, None).unwrap().len(), 2);
        for bad in [
            &["tell Sam hello"][..],
            &["open powershell"],
            &["click"],
            &["record 5"],
            &["press {{key}}"],
            &["type {{a}}", "type {{b}}"],
        ] {
            assert!(steps(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn local_command_conversion_validates_cleanly() {
        let local = glide_core::commands::parse_local("öppna anteckningar", "sv").unwrap();
        let mut steps = vec![step_out_to_step(local)];
        assert!(glide_core::validate::validate_steps(&mut steps, false).is_ok());
        assert_eq!(steps[0].action, "open");
        assert_eq!(steps[0].text.as_deref(), Some("notepad"));

        // Any installed app name opens directly on the local fast-path
        let discord = glide_core::commands::parse_local("öppna Discord", "sv").unwrap();
        let mut d_steps = vec![step_out_to_step(discord)];
        assert!(glide_core::validate::validate_steps(&mut d_steps, false).is_ok());
        assert_eq!(d_steps[0].action, "open");
        assert_eq!(d_steps[0].text.as_deref(), Some("discord"));

        // Shell interpreters remain blocked
        assert!(glide_core::commands::parse_local("öppna powershell", "sv").is_none());
    }

    #[tokio::test]
    async fn a_stopped_task_ends_before_the_next_one_starts() {
        let working = Arc::new(Working::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (free, mut is_free) = mpsc::unbounded_channel();
        let running = Arc::new(AtomicBool::new(true));
        working.tasks.fetch_add(1, Ordering::SeqCst);
        let guard = RunningGuard { running: running.clone(), working: working.clone(), free };
        let stop = cancel.clone();
        let join = tokio::spawn(async move {
            let _guard = guard;
            while !stop.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let over = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let mut active = Some(ActiveTaskHandle { running, over: over.clone(), stopped: stopped.clone(), join, kind: Kind::Steps });
        assert!(end_stopped_task(&mut active, &cancel).await);
        assert!(active.is_some(), "nobody pressed Stop");
        assert_eq!(working.tasks.load(Ordering::SeqCst), 1);
        cancel.store(true, Ordering::SeqCst);
        assert!(end_stopped_task(&mut active, &cancel).await);
        assert!(active.is_none() && over.load(Ordering::SeqCst) && stopped.load(Ordering::SeqCst));
        assert_eq!(working.tasks.load(Ordering::SeqCst), 0);
        assert!(is_free.try_recv().is_ok(), "the loop hears that there is room again");
    }

    #[test]
    fn only_what_needs_no_ai_stays_on_the_pc() {
        let cfg = AppConfig { language: crate::config::Language::Sv, ..Default::default() };
        for words in ["öppna anteckningar", "visa nummer", "status", "run workflow find-text with x", "Skrolla ner", "öppna svt.se"] {
            assert!(needs_no_ai(words, Numbers::None, &cfg, true), "{words}");
        }
        for words in [
            "klicka på Skicka", "vad är klockan i Tokyo?", "öppna Chrome och sök efter väder",
            // About something on the screen, and not the name of an app.
            "öppna första resultatet", "öppna senaste mejlet", "öppna den", "open the second link",
            // What to write, and not the very words.
            "skriv ett mejl till Johan", "Skriv en lista med tio filmer", "skriv ut dokumentet", "skriv att jag kommer på fredag",
        ] {
            assert!(!needs_no_ai(words, Numbers::None, &cfg, true), "{words}");
        }
        for words in ["skriv ”jag kommer på fredag”", "type hello there", "Skriv \"hej\""] {
            assert!(needs_no_ai(words, Numbers::None, &cfg, true), "{words}");
        }
        assert_eq!(in_quotes(" ”jag kommer” "), Some("jag kommer"));
        for not_all in ["”a” och ”b”", "hej", "”", "””"] {
            assert_eq!(in_quotes(not_all), None, "{not_all}");
        }
        // Without a key there is nobody else to ask.
        assert!(needs_no_ai("öppna första resultatet", Numbers::None, &cfg, false));
        assert!(needs_no_ai("skriv hej", Numbers::None, &cfg, false));
        // A number means something only while numbers are shown.
        assert!(needs_no_ai("klicka 7", Numbers::Shown, &cfg, true));
        // Said aloud, the AI does the built-in commands itself.
        assert!(for_glide_itself("visa nummer", Numbers::None, &cfg));
        assert!(!for_glide_itself("öppna anteckningar", Numbers::None, &cfg));
    }

    use serde_json::{json, Value};

    /// Everything that happened between Glide and the stand-in: when it was, in which
    /// connection, and what Glide sent.
    type Log = Arc<std::sync::Mutex<Vec<(Instant, usize, Value)>>>;

    async fn glide_with_a_stand_in(
        name: &str,
        play: impl FnMut(usize, &Value) -> Vec<(u64, Value)> + Send + 'static,
    ) -> (RuntimeHandle, std::sync::mpsc::Receiver<UiEvent>, Log) {
        glide_on(Desktop::default(), AppConfig::default(), name, play).await
    }

    /// All of Glide on a made-up PC, against a stand-in for Google. `play` gets each
    /// message and which connection it came in, and says what to send back and after how
    /// many milliseconds. A text instead of a message closes the connection.
    async fn glide_on(
        pc: Desktop,
        cfg: AppConfig,
        name: &str,
        play: impl FnMut(usize, &Value) -> Vec<(u64, Value)> + Send + 'static,
    ) -> (RuntimeHandle, std::sync::mpsc::Receiver<UiEvent>, Log) {
        glide_as_set(pc, AppConfig { allow_all: true, ..cfg }, name, play).await
    }

    /// The same, with the settings just as they are given.
    async fn glide_as_set(
        pc: Desktop,
        cfg: AppConfig,
        name: &str,
        play: impl FnMut(usize, &Value) -> Vec<(u64, Value)> + Send + 'static,
    ) -> (RuntimeHandle, std::sync::mpsc::Receiver<UiEvent>, Log) {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let key = format!("AIzaTest{name}");
        google::STAND_INS.lock().unwrap().insert(key.clone(), format!("ws://{}/", listener.local_addr().unwrap()));
        let log = Log::default();
        let (written, play) = (log.clone(), Arc::new(std::sync::Mutex::new(play)));
        tokio::spawn(async move {
            for connection in 0.. {
                let Ok((tcp, _)) = listener.accept().await else { return };
                let (log, play) = (written.clone(), play.clone());
                tokio::spawn(async move {
                    let (mut write, mut read) = tokio_tungstenite::accept_async(tcp).await.unwrap().split();
                    let (send, mut to_send) = mpsc::unbounded_channel::<Value>();
                    loop {
                        tokio::select! {
                            Some(reply) = to_send.recv() => {
                                let msg = match reply.as_str() {
                                    Some(why) => Message::Close(Some(CloseFrame { code: CloseCode::from(why.parse::<u16>().unwrap()), reason: "".into() })),
                                    None => Message::Text(reply.to_string().into()),
                                };
                                let _ = write.send(msg).await;
                            }
                            msg = read.next() => {
                                let Some(Ok(msg)) = msg else {
                                    log.lock().unwrap().push((Instant::now(), connection, json!("hung up")));
                                    return;
                                };
                                let Message::Text(msg) = msg else { continue };
                                let msg: Value = serde_json::from_str(&msg).unwrap();
                                let mut replies = play.lock().unwrap()(connection, &msg);
                                let (send, now) = (send.clone(), Instant::now());
                                log.lock().unwrap().push((now, connection, msg));
                                // Always in order, also on a slow PC.
                                replies.sort_by_key(|(after, _)| *after);
                                tokio::spawn(async move {
                                    for (after, reply) in replies {
                                        tokio::time::sleep_until((now + Duration::from_millis(after)).into()).await;
                                        let _ = send.send(reply);
                                    }
                                });
                            }
                        }
                    }
                });
            }
        });
        let mut cfg = cfg;
        cfg.set_api_key(&key).unwrap();
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        (spawn_runtime(cfg, pc.clone(), Ui::new(ui_tx, Arc::new(|| {})), false), ui_rx, log)
    }

    fn ready() -> (u64, Value) {
        (0, json!({"setupComplete": {}}))
    }

    /// The AI asks for steps.
    fn call(id: &str, steps: Value) -> Value {
        json!({"toolCall": {"functionCalls": [{"id": id, "name": "desktop", "args": {"steps": steps}}]}})
    }

    fn says(text: &str) -> Value {
        json!({"serverContent": {"outputTranscription": {"text": text}, "turnComplete": true}})
    }

    /// Nothing here touches the desktop, so waiting is all that is asked for.
    fn waits(seconds: u64) -> Value {
        json!([{"action": "wait", "target": "Nothing has this name 4711", "seconds": seconds, "effect": "none"}])
    }

    /// What it's called when that is over. How long it took depends on the PC.
    fn has_waited(result: &str) -> bool {
        result.contains("Waited ") && result.contains(" s, but “Nothing has this name 4711” hasn’t come up")
    }

    /// What the AI gets to read and look at.
    fn parts(msg: &Value) -> impl Iterator<Item = &Value> {
        msg["clientContent"]["turns"][0]["parts"].as_array().into_iter().flatten()
    }

    /// What the person wrote, and not what Glide says about a picture.
    fn words(msg: &Value) -> Option<&str> {
        parts(msg).filter_map(|part| part["text"].as_str()).find(|words| !words.starts_with("[Glide]"))
    }

    /// What Glide says about the pictures, all that it has sent and in that order.
    fn labels(log: &Log) -> Vec<String> {
        let log = log.lock().unwrap();
        let pictures = log.iter().filter(|(_, _, msg)| is_a_picture(msg));
        pictures.map(|(_, _, msg)| parts(msg).next().and_then(|part| part["text"].as_str()).unwrap_or("").to_string()).collect()
    }

    fn answer(msg: &Value) -> Option<(&str, &str)> {
        let answer = &msg["toolResponse"]["functionResponses"][0];
        Some((answer["id"].as_str()?, answer["response"]["result"].as_str()?))
    }

    /// How long to wait for something that surely comes, on a slow PC with much else to do.
    const PATIENCE: Duration = Duration::from_secs(40);

    /// The first thing in the log that `find` finds something in. Waits for it.
    async fn when<T>(log: &Log, find: impl Fn(usize, &Value) -> Option<T>) -> (Instant, T) {
        let began = Instant::now();
        while began.elapsed() < PATIENCE {
            if let Some(found) = log.lock().unwrap().iter().find_map(|(at, n, msg)| Some((*at, find(*n, msg)?))) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let seen: Vec<String> = log.lock().unwrap().iter().map(|(_, n, m)| format!("{n}: {:.120}", m.to_string())).collect();
        panic!("it never came. Glide sent {seen:#?}");
    }

    fn write(glide: &RuntimeHandle, words: &str) {
        glide.cmd_tx.send(AppCommand::SendPrompt(words.into())).unwrap();
    }

    /// All the words that Google has got, in lower case (including quoted history turns).
    fn told(log: &Log) -> String {
        let log = log.lock().unwrap();
        let is_history = |msg: &Value| parts(msg).any(|p| p["text"].as_str().is_some_and(|t| t.contains("Earlier conversation context")));
        let words = log.iter().map(|(_, _, msg)| msg).filter(|msg| msg.get("setup").is_some() || words(msg).is_some() || is_history(msg));
        words.map(|msg| msg.to_string().to_lowercase()).collect::<Vec<_>>().join(" ")
    }

    /// Wait for something that Google has no part in. The list of apps may have to be made
    /// first.
    async fn until(is_so: impl Fn() -> bool) {
        let began = Instant::now();
        while began.elapsed() < PATIENCE {
            if is_so() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it never came");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_the_ai_asks_for_is_done() {
        let mut steps = vec![
            waits(1),
            json!([{"action": "wait", "effect": "none"}, {"action": "press", "effect": "none"}]),
            waits(1),
        ].into_iter().enumerate();
        let pc = Desktop::default();
        let screen = pc.clone();
        let (glide, _ui, log) = glide_on(pc, AppConfig::default(), "Done", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => {
                if words(msg) == Some("please do part 2") {
                    screen.world().paint(0, [300, 300, 900, 600], 40);
                }
                steps.next().map(|(n, s)| vec![(300, call(&format!("c{n}"), s))]).unwrap_or_default()
            }
            _ if answer(msg).is_some() => vec![(0, says("Done."))],
            _ => vec![],
        }).await;
        for n in 0..3 {
            write(&glide, &format!("please do part {n}"));
            let id = format!("c{n}");
            let (_, result) = when(&log, |_, msg| answer(msg).filter(|(i, _)| *i == id).map(|(_, r)| r.to_string())).await;
            if n == 1 {
                // The conversation goes on after steps that couldn't be used, and the AI hears why.
                assert!(result.contains("Nothing was done") && result.contains("Step 2 (`press`) needs `text`"), "{result}");
            } else {
                assert!(has_waited(&result), "{result}");
            }
        }
        // It sees the screen with the first request, and after steps that changed it. What it
        // has seen already isn't sent once more.
        let log = log.lock().unwrap();
        let sent = log.iter().filter(|(_, _, msg)| is_a_picture(msg) || words(msg).is_some() || answer(msg).is_some());
        let order: Vec<_> = sent.map(|(_, _, msg)| (words(msg), answer(msg).map(|(id, _)| id), is_a_picture(msg))).collect();
        assert_eq!(order, [
            (Some("please do part 0"), None, true),
            (None, Some("c0"), false),
            (Some("please do part 1"), None, false),
            (None, Some("c1"), false),
            (Some("please do part 2"), None, false),
            (None, None, true),
            (None, Some("c2"), false),
        ]);
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Someone changes their mind in the middle of it all.
    #[tokio::test(flavor = "multi_thread")]
    async fn new_words_end_the_steps_and_come_after_what_was_done() {
        let (glide, _ui, log) = glide_with_a_stand_in("Changed", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("write to Anna") => vec![(0, call("a", waits(20))), (50, call("b", waits(20)))],
            _ => vec![],
        }).await;
        write(&glide, "write to Anna");
        when(&log, |_, msg| words(msg).map(|_| ())).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let wrote = Instant::now();
        write(&glide, "no, to Johan");
        let (answered, result) = when(&log, |_, msg| answer(msg).filter(|(id, _)| *id == "a").map(|(_, r)| r.to_string())).await;
        assert!(answered - wrote < Duration::from_secs(4), "{:?}", answered - wrote);
        assert!(result.contains("said something new"), "{result}");
        let (told, _) = when(&log, |_, msg| words(msg).filter(|w| w.contains("Johan")).map(|_| ())).await;
        assert!(told >= answered, "the AI hears what was done first");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// “Stopp” ends the steps at once, but it takes a moment more to know that nothing comes
    /// after it. No picture of what they led to leaves the PC meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_picture_leaves_the_pc_after_a_spoken_stop() {
        let (glide, _ui, log) = glide_with_a_stand_in("StopPicture", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(0, call("a", waits(20))), (600, heard("Stopp"))],
            _ => vec![],
        }).await;
        write(&glide, "do something");
        when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let pictures = log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
        assert_eq!(pictures, 1, "only the one that went with the words: {:#?}", sent(&log));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stop_ends_it_at_once_and_nothing_more_is_sent() {
        let (glide, _ui, log) = glide_with_a_stand_in("Stop", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            // The person says it aloud, in the middle of the steps.
            _ if words(msg).is_some() => vec![
                (0, call("a", waits(20))),
                (700, json!({"serverContent": {"inputTranscription": {"text": "Nej, stopp stopp!"}}})),
            ],
            _ => vec![],
        }).await;
        write(&glide, "do something long");
        let (began, _) = when(&log, |_, msg| words(msg).map(|_| ())).await;
        let (ended, _) = when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        assert!(ended - began < Duration::from_secs(4), "{:?}", ended - began);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(log.lock().unwrap().iter().all(|(_, _, msg)| answer(msg).is_none()));
        // The next request begins from the beginning.
        write(&glide, "do something else");
        when(&log, |n, msg| (n == 1).then(|| words(msg)).flatten().map(|_| ())).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn escape_in_any_app_ends_it() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "Escape", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(0, call("a", waits(20)))],
            _ => vec![],
        }).await;
        write(&glide, "do something long");
        when(&log, |_, msg| words(msg).map(|_| ())).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        pc.world().person_presses_escape();
        let pressed = Instant::now();
        let (ended, _) = when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        assert!(ended - pressed < Duration::from_secs(1), "{:?}", ended - pressed);
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The last thing the bar says is that it stopped.
        let last = ui.try_iter().filter_map(|e| if let UiEvent::Status { text, .. } = e { Some(text) } else { None }).last();
        assert_eq!(last.as_deref(), Some("Stopped."));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_said_aloud_is_not_ended_by_its_own_words() {
        let (glide, _ui, log) = glide_with_a_stand_in("Own", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            // Google sends the words just after the steps they led to.
            _ if words(msg).is_some() => vec![
                (0, call("a", waits(1))),
                (300, json!({"serverContent": {"inputTranscription": {"text": "Vänta en sekund"}}})),
                // The model repeats itself before it has the answer, and afterwards.
                (400, call("b", waits(1))),
            ],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(0, says("Klart."))],
            _ => vec![],
        }).await;
        write(&glide, "wait a second");
        let find = |id: &'static str| move |_: usize, msg: &Value| answer(msg).filter(|(i, _)| *i == id).map(|(_, r)| r.to_string());
        let (_, twice) = when(&log, find("b")).await;
        assert!(twice.contains("being done right now"), "{twice}");
        let (_, result) = when(&log, find("a")).await;
        assert!(has_waited(&result), "{result}");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_that_google_takes_back_gets_no_answer() {
        let (glide, _ui, log) = glide_with_a_stand_in("Back", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("first") => vec![
                (0, call("a", waits(20))),
                (500, json!({"toolCallCancellation": {"ids": ["a"]}})),
                (900, call("b", waits(1))),
            ],
            _ => vec![],
        }).await;
        write(&glide, "first");
        let (_, result) = when(&log, |_, msg| answer(msg).filter(|(id, _)| *id == "b").map(|(_, r)| r.to_string())).await;
        assert!(result.starts_with("Before that, this was done:") && has_waited(&result), "{result}");
        assert!(log.lock().unwrap().iter().all(|(_, _, msg)| answer(msg).is_none_or(|(id, _)| id != "a")));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The connection breaks in the middle of a task, and then once more right after an
    /// answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_broken_connection_is_renewed_and_the_task_goes_on() {
        let (glide, ui, log) = glide_with_a_stand_in("Renew", |n, msg| match n {
            _ if msg.get("setup").is_some() => vec![ready()],
            0 if words(msg).is_some() => vec![(0, call("a", waits(1))), (300, json!("1011"))],
            1 if words(msg).is_some() => vec![(700, call("b", waits(1)))],
            1 if answer(msg).is_some() => vec![(0, json!("1011"))],
            2 if words(msg).is_some() => vec![(700, call("c", waits(1)))],
            2 if answer(msg).is_some() => vec![(0, says("Done."))],
            _ => vec![],
        }).await;
        write(&glide, "find the invoice");
        let (_, history_msg) = when(&log, |n, msg| (n == 1 && parts(msg).any(|p| p["text"].as_str().is_some_and(|t| t.contains("Earlier conversation context")))).then(|| msg.to_string())).await;
        let (_, setup) = when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then(|| msg.to_string())).await;
        assert!(!setup.contains("The user: find the invoice"), "untrusted memory must not be in systemInstruction");
        assert!(history_msg.contains("The user: find the invoice"), "{history_msg:.300}");
        let (_, again) = when(&log, |n, msg| (n == 1).then(|| words(msg)).flatten().map(str::to_string)).await;
        // What was done for the call that got lost comes first.
        assert!(has_waited(&again) && again.contains("go on with this") && again.contains("find the invoice"), "{again}");
        when(&log, |n, msg| (n == 2 && answer(msg).is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!ui.try_iter().any(|event| matches!(event, UiEvent::Error(_))), "nobody had to notice");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// A sharp picture is as much for Google to take in as half a minute of sound, so the AI
    /// only gets one when there is something for it to do.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_screen_is_shown_when_someone_begins_to_talk() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "Shown", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("berätta") => {
                let aloud = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAAAAAA"}}]}}});
                let mut said = vec![(100, heard("Berätta något"))];
                said.extend((0..40).map(|n| (200 + n * 100, aloud.clone())));
                said
            }
            _ => vec![],
        }).await;
        let pictures = || log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
        listen(&glide, &log).await;
        assert_eq!(pictures(), 1, "one when it begins");
        pc.world().paint(0, [100, 100, 900, 700], 200);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(pictures(), 1, "nobody has said anything");
        say(&glide, "ett", 700).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pictures(), 2);
        // It looks the same now, so there is nothing to show.
        say(&glide, "två", 700).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pictures(), 2);
        // While the AI talks, a cough mustn't cut it off. A sentence does that anyway.
        say(&glide, "berätta", 200).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        pc.world().paint(0, [100, 100, 900, 700], 90);
        say(&glide, "host", 300).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(pictures(), 2);
        say(&glide, "jag menar något annat", 1300).await;
        assert_eq!(pictures(), 3);
        // None of them ask the AI for anything.
        let asks = |msg: &Value| msg["clientContent"]["turnComplete"] == true;
        assert!(!log.lock().unwrap().iter().any(|(_, _, msg)| asks(msg)));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// “Ja” is over before the loop looks around the next time.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_short_word_is_enough_to_show_the_screen() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "Short", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        for n in 1..6u8 {
            pc.world().paint(0, [100, 100, 900, 700], n * 40);
            tokio::time::sleep(Duration::from_millis(330)).await;
            say(&glide, "ja", 90).await;
            tokio::time::sleep(Duration::from_millis(330)).await;
            let pictures = log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
            assert_eq!(pictures, 1 + usize::from(n), "{:#?}", sent(&log));
        }
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Someone who talks for long may scroll meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_who_goes_on_talking_shows_the_screen_now_and_then() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "NowAndThen", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        glide.person.voice.begins(Instant::now());
        for n in 0..60u8 {
            pc.world().paint(0, [100, 100, 900, 700], n * 4);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let pictures = log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pictures, 3, "at first, when they began and four seconds later");
    }

    /// All of the answer to a call.
    fn answered(id: &'static str) -> impl Fn(usize, &Value) -> Option<String> {
        move |_, msg| answer(msg).filter(|(i, _)| *i == id).map(|(_, result)| result.to_string())
    }

    /// Settings for talking, without a speaker and Whisper.
    fn quietly(allow_all: bool) -> AppConfig {
        AppConfig { allow_all, gemini_live_reply_audio: false, act_while_speaking: false, ..Default::default() }
    }

    /// What Google sends while someone says something, from `at` milliseconds on.
    fn someone_says(words: &str, at: u64) -> Vec<(u64, Value)> {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        vec![
            (at, voice(true)),
            (at + 700, voice(false)),
            (at + 1400, json!({"serverContent": {"inputTranscription": {"text": words}}})),
        ]
    }

    fn is_a_picture(msg: &Value) -> bool {
        parts(msg).any(|part| part["inlineData"].is_object())
    }

    /// A call only comes when all of its text is written. Meanwhile the person has gone to
    /// a chat, and doesn't want the letter there.
    async fn a_letter_is_never_written_in_a_chat(name: &str, follow_screen: bool) {
        let pc = Desktop::default();
        let mut begun = false;
        let letter = "Hej Anna! Vi ses på fredag klockan tre, om det passar dig. ".repeat(3);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig { follow_screen, ..quietly(true) }, name, move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Skriv ett brev till Anna", 500);
                plays.push((4000, call("a", json!([
                    {"action": "type", "text": letter, "effect": "none"},
                    {"action": "press", "text": "enter", "effect": "none"},
                ]))));
                plays
            }
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        when(&log, |_, msg| is_a_picture(msg).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(2300)).await;
        pc.world().person_presses();
        pc.world().bring_id(200);
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let world = pc.world();
        assert!(world.typed.is_empty() && world.did.is_empty(), "{:?}, {:?}: {result}", world.typed, world.did);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn text_goes_to_the_window_from_before_the_ai_began_to_write() {
        a_letter_is_never_written_in_a_chat("Letter", true).await;
        // The AI only sees the first screen, so its picture stays the same.
        a_letter_is_never_written_in_a_chat("Chosen", false).await;
    }

    /// Someone sees how Glide answers, writes an instruction and tries it at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn new_settings_count_for_the_next_request() {
        let (glide, _ui, log) = glide_as_set(Desktop::default(), quietly(true), "Settings", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(300, says("Hello."))],
            _ => vec![],
        }).await;
        write(&glide, "hello there");
        when(&log, |_, msg| words(msg).map(|_| ())).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut changed = AppConfig { instructions: "Always answer in rhyme".into(), ..quietly(true) };
        changed.set_api_key("AIzaTestSettings").unwrap();
        glide.cmd_tx.send(AppCommand::UpdateConfig(changed)).unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        write(&glide, "how are you today");
        let (_, connection) = when(&log, |n, msg| words(msg).filter(|w| w.contains("today")).map(|_| n)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let knows = log.lock().unwrap().iter().any(|(_, n, msg)| *n == connection && msg.get("setup").is_some() && msg.to_string().contains("in rhyme"));
        assert!(knows, "connection {connection} has never heard of it");
    }

    /// Questions that come up and go away, until `stop`.
    async fn questions(ui: &std::sync::mpsc::Receiver<UiEvent>, stop: Duration) -> (usize, usize, bool) {
        let began = Instant::now();
        let (mut up, mut gone, mut told, mut open) = (0, 0, false, Vec::<ApprovalPrompt>::new());
        while began.elapsed() < stop {
            for event in ui.try_iter() {
                match event {
                    UiEvent::ApprovalNeeded(prompt) => {
                        up += 1;
                        open.push(prompt);
                    }
                    UiEvent::SaidYes => told = true,
                    _ => {}
                }
            }
            let before = open.len();
            open.retain(|prompt| !prompt.reply.is_closed());
            gone += before - open.len();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (up, gone, told)
    }

    /// Someone who talks to Glide says yes to a question. Only the button counts, and it has
    /// to be there for them to press.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spoken_yes_leaves_the_question_and_a_spoken_no_is_enough() {
        for (name, words, gone) in [("Yes", "Ja, skicka", 0), ("No", "Nej tack", 1)] {
            let pc = Desktop::default();
            let mut begun = false;
            let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                    let mut plays = someone_says("Skicka mejlet", 500);
                    plays.push((2300, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}]))));
                    // Google takes the call back as soon as it hears a voice.
                    plays.push((3600, json!({"toolCallCancellation": {"ids": ["a"]}})));
                    plays.extend(someone_says(words, 3500));
                    plays
                }
                _ => vec![],
            }).await;
            glide.cmd_tx.send(AppCommand::Talk(true)).unwrap();
            when(&log, |_, msg| is_a_picture(msg).then_some(())).await;
            let seen = questions(&ui, Duration::from_millis(7000)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(seen, (1, gone, gone == 0), "{words}: how many came up, went away, and whether it was told");
            assert!(pc.world().did.is_empty(), "nobody pressed Allow");
        }
    }

    /// They say yes and press Allow at the same time, as people do.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_someone_allows_is_done_also_when_they_say_yes_too() {
        let pc = Desktop::default();
        let mut begun = false;
        let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), "Both", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Skicka mejlet", 500);
                plays.push((2300, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}]))));
                plays.extend(someone_says("Ja", 4000));
                plays
            }
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::Talk(true)).unwrap();
        let mut allowed = false;
        for _ in 0..600 {
            for event in ui.try_iter() {
                if let UiEvent::ApprovalNeeded(prompt) = event {
                    // The button, half a second after they began to say it.
                    tokio::time::sleep(Duration::from_millis(2100)).await;
                    allowed = prompt.reply.send(true).is_ok();
                }
            }
            if allowed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(allowed && pc.world().did.len() == 1, "{result}");
    }

    /// The AI has looked at the other screen. The next thing someone says is about the
    /// window they work in.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spoken_request_begins_at_the_window_in_use() {
        let mut begun = false;
        let (glide, _ui, log) = glide_as_set(Desktop::default(), quietly(true), "Anew", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Vad finns det på den andra skärmen?", 500);
                plays.push((2300, call("a", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}]))));
                plays
            }
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => {
                let mut plays = vec![(0, says("Det finns en chatt."))];
                plays.extend(someone_says("Skrolla ner i brevet", 3000));
                plays.push((5500, call("b", json!([{"action": "scroll", "dy": 600, "effect": "none"}]))));
                plays
            }
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::Talk(true)).unwrap();
        let (_, result) = when(&log, answered("a")).await;
        assert!(result.contains("The picture shows screen 2 of 2"), "{result}");
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(result.contains("The picture shows screen 1 of 2"), "{result}");
    }

    /// “Stäng chatten på den andra skärmen”, with a letter in front on this one.
    #[tokio::test(flavor = "multi_thread")]
    async fn keys_go_to_the_screen_that_the_ai_has_gone_to() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Other", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(300, call("a", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}])))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(700, call("b", json!([{"action": "press", "text": "alt+f4", "effect": "none"}])))],
            _ => vec![],
        }).await;
        write(&glide, "close the chat on the other screen");
        let (_, result) = when(&log, answered("b")).await;
        let did = pc.world().did.clone();
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(did, ["forward 200", "press alt+f4 in 200"], "{result}");
    }

    /// Live models often send the same call once more right after it's done, also when Glide
    /// has clicked somewhere else than where they pointed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_is_only_done_once_wherever_it_ended_up() {
        use crate::made_up::found;
        use crate::servers::How;
        let click_at = |target: &str, x: u32, y: u32| json!([{"action": "click", "target": target, "x": x, "y": y, "effect": "none"}]);
        let a_panel_opens = |pc: &Desktop| pc.world().leads_to = Some(Box::new(|w, _| {
            let shade = 40 + (w.did.len() as u8) * 60;
            w.paint(0, [1400, 900, 900, 400], shade);
        }));
        // Looked up before a question, the click goes to the middle of the button.
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, _, _| found(How::Name, words, (1350, 720))));
        a_panel_opens(&pc);
        let (glide, _ui, log) = glide_as_set(pc.clone(), quietly(false), "Careful", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click_at("Nästa", 500, 500)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(600, call("b", click_at("Nästa", 500, 500)))],
            _ => vec![],
        }).await;
        write(&glide, "next");
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(second.contains("Already done") && pc.world().did.len() == 1, "{second}");
        // Pointed out in an enlarged picture, where the numbers mean something else.
        for (name, target) in [("Closer", "gear icon"), ("Wordless", "")] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(|_, at, _| found(How::Other, "", at.unwrap_or_default())));
            a_panel_opens(&pc);
            let again = if target.is_empty() { json!([{"action": "click", "x": 400, "y": 500, "effect": "none"}]) } else { click_at(target, 400, 500) };
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", click_at("gear icon", 800, 200)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(600, call("b", again.clone()))],
                _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(600, call("c", again.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "change the colours on this page for me");
            let (_, third) = when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(third.contains("Already done"), "{name}: {third}");
            assert_eq!(pc.world().did, ["click 1971,288"], "{name}");
        }
    }

    /// The thing isn't in the enlarged picture. The AI points right at it on the whole screen,
    /// without saying so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_place_on_the_whole_screen_counts_after_an_enlarged_picture() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        // “Exportera” is at (300, 600), which is pixel 768, 864.
        pc.world().finds = Some(Box::new(|words, at, exact| {
            let reach = if exact { 77 } else { 384 };
            match at {
                Some((x, y)) if (x - 768).abs() <= reach && (y - 864).abs() <= reach / 2 => found(How::Name, words, (768, 864)),
                _ => Answer::default(),
            }
        }));
        let click_at = |x: u32, y: u32| json!([{"action": "click", "target": "Exportera", "x": x, "y": y, "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Whole", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click_at(800, 200)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(600, call("b", click_at(300, 600)))],
            _ => vec![],
        }).await;
        write(&glide, "export this for me please");
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().did, ["click 768,864"], "{result}");
    }

    fn clicks_at(target: &str, x: u32) -> Value {
        json!([{"action": "click", "target": target, "x": x, "y": 500, "effect": "none"}])
    }

    /// The browser comes up on the other screen, and later the person goes back.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_sees_the_screen_where_things_happen() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("click") {
            w.after(300, |w| w.bring(Window { id: 300, app: "browser.exe", pid: 1300, screen: 1, field: None }));
        }));
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Screens", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some_and(|w| w.contains("read more")) => vec![(300, call("a", clicks_at("Läs mer", 500)))],
            _ if words(msg).is_some_and(|w| w.contains("other")) => vec![(300, call("b", json!([{"action": "switch_screen", "screen": 1, "effect": "none"}])))],
            _ if words(msg).is_some() => vec![(300, call("c", json!([{"action": "scroll", "dy": 600, "effect": "none"}])))],
            _ if answer(msg).is_some() => vec![(0, says("Done."))],
            _ => vec![],
        }).await;
        write(&glide, "read more");
        let (_, result) = when(&log, answered("a")).await;
        assert!(result.contains("in use is on screen 2") && result.contains("The picture shows screen 2 of 2"), "{result}");
        // The AI looks at another screen by itself. The next request is about the window in use.
        write(&glide, "what is on the other one");
        let (_, result) = when(&log, answered("b")).await;
        assert!(result.contains("The picture shows screen 1 of 2"), "{result}");
        write(&glide, "go on reading");
        let (_, result) = when(&log, answered("c")).await;
        assert!(result.contains("The picture shows screen 2 of 2"), "{result}");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_chosen_in_settings_is_the_one_for_new_requests() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        pc.world().apps.insert("spotify".into(), (Duration::from_millis(50), Window { id: 300, app: "spotify.exe", pid: 1300, screen: 1, field: None }));
        let cfg = AppConfig { follow_screen: false, screen_index: 0, ..Default::default() };
        let (glide, _ui, log) = glide_on(pc.clone(), cfg, "Chosen", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some_and(|w| w.contains("music")) => vec![(300, call("a", json!([{"action": "open", "text": "spotify", "effect": "none"}])))],
            _ if words(msg).is_some() => vec![(300, call("b", waits(1)))],
            _ if answer(msg).is_some() => vec![(0, says("Done."))],
            _ => vec![],
        }).await;
        write(&glide, "I want music");
        let (_, result) = when(&log, answered("a")).await;
        assert!(result.contains("The picture shows screen 2 of 2"), "{result}");
        write(&glide, "wait for it");
        let (_, result) = when(&log, answered("b")).await;
        assert!(result.contains("The picture shows screen 1 of 2"), "{result}");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// “Nästa” … “en gång till”, before Glide has seen what came of the first one.
    #[tokio::test(flavor = "multi_thread")]
    async fn once_more_is_done_once_more() {
        let pc = Desktop::default();
        pc.world().leads_to = Some(Box::new(|w, _| {
            let shade = 40 + (w.did.len() as u8) * 60;
            w.paint(0, [400, 400, 900, 600], shade);
        }));
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Again", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![
                (0, call("a", clicks_at("Nästa", 500))),
                (250, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
                (700, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
            ],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1200, call("b", clicks_at("Nästa", 500)))],
            // The AI repeats itself, and nobody has said anything new.
            _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(100, call("c", clicks_at("Nästa", 500)))],
            _ => vec![],
        }).await;
        write(&glide, "next");
        let (_, result) = when(&log, answered("b")).await;
        assert!(result.contains("Clicked “Nästa”"), "{result}");
        let (_, result) = when(&log, answered("c")).await;
        assert!(result.contains("Already done"), "{result}");
        assert_eq!(pc.world().did.len(), 2);
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Google says goodbye a while before it hangs up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_connection_that_ends_is_not_renewed_in_the_middle_of_an_answer() {
        let piece = |text: &str| json!({"serverContent": {"outputTranscription": {"text": text}}});
        let (glide, ui, log) = glide_with_a_stand_in("Goodbye", move |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && words(msg).is_some() => vec![
                (0, json!({"goAway": {"timeLeft": "50s"}})),
                (100, piece("It is ")),
                (1500, piece("14:32.")),
                (1550, json!({"serverContent": {"turnComplete": true}})),
            ],
            _ if words(msg).is_some() => vec![(0, says("Yes."))],
            _ => vec![],
        }).await;
        write(&glide, "what time is it in Tokyo?");
        let (asked, _) = when(&log, |_, msg| words(msg).map(|_| ())).await;
        let (ended, _) = when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        assert!(ended - asked > Duration::from_millis(3000), "{:?}", ended - asked);
        let said: String = ui.try_iter().filter_map(|e| if let UiEvent::ReplyDelta(text) = e { Some(text) } else { None }).collect();
        assert_eq!(said, "It is 14:32.");
        // Someone who goes on knows nothing of it, and neither does the AI.
        write(&glide, "are you sure?");
        let (_, setup) = when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then(|| msg.to_string())).await;
        assert!(!setup.contains("It is 14:32."), "untrusted memory must not be in systemInstruction");
        let (_, history_msg) = when(&log, |n, msg| (n == 1 && parts(msg).any(|p| p["text"].as_str().is_some_and(|t| t.contains("Earlier conversation context")))).then(|| msg.to_string())).await;
        assert!(history_msg.contains("what time is it in Tokyo?") && history_msg.contains("You: It is 14:32."), "{history_msg:.400}");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// There is no quiet moment before Google hangs up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_goes_on_over_a_goodbye() {
        let (glide, ui, log) = glide_with_a_stand_in("Hurry", |n, msg| match n {
            _ if msg.get("setup").is_some() => vec![ready()],
            0 if words(msg).is_some() => vec![(0, call("a", waits(2))), (100, json!({"goAway": {"timeLeft": "5s"}}))],
            1 if words(msg).is_some() => vec![(700, says("Done."))],
            _ => vec![],
        }).await;
        write(&glide, "find the invoice");
        let (_, again) = when(&log, |n, msg| (n == 1).then(|| words(msg)).flatten().map(str::to_string)).await;
        assert!(has_waited(&again) && again.contains("find the invoice"), "{again}");
        assert!(!ui.try_iter().any(|event| matches!(event, UiEvent::Error(_))));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Continue is pressed after the pause, and the AI has to know what it was about.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_that_was_paused_is_remembered() {
        let mut calls = 0;
        let (glide, ui, log) = glide_with_a_stand_in("Paused", move |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            // Steps that can't be used count as rounds too, and take no time.
            _ if n == 0 && (words(msg).is_some() || answer(msg).is_some()) => {
                calls += 1;
                vec![(0, call(&format!("c{calls}"), json!([{"action": "press", "effect": "none"}])))]
            }
            _ => vec![],
        }).await;
        write(&glide, "answer Anna and say yes");
        when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        let events: Vec<UiEvent> = ui.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, UiEvent::Unfinished { request, .. } if request == "answer Anna and say yes")));
        glide.cmd_tx.send(AppCommand::Continue("yes, do that".into())).unwrap();
        let (_, setup) = when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then(|| msg.to_string())).await;
        assert!(!setup.contains("answer Anna"), "untrusted memory must not be in systemInstruction");
        let (_, history_msg) = when(&log, |n, msg| (n == 1 && parts(msg).any(|p| p["text"].as_str().is_some_and(|t| t.contains("Earlier conversation context")))).then(|| msg.to_string())).await;
        assert!(history_msg.contains("The user: answer Anna and say yes"), "{history_msg:.400}");
        // Stop forgets it.
        glide.cancel_flag.store(true, Ordering::SeqCst);
        glide.cmd_tx.send(AppCommand::StopAll).unwrap();
        write(&glide, "something else");
        let (_, setup) = when(&log, |n, msg| (n == 2 && msg.get("setup").is_some()).then(|| msg.to_string())).await;
        assert!(!setup.contains("Anna"), "{setup:.400}");
        assert!(!log.lock().unwrap().iter().any(|(_, n, m)| *n == 2 && m.to_string().contains("Anna")));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// “Öppna anteckningar⏎och skriv hej⏎”: the first line needs no AI, and the second one
    /// comes before the window does.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_knows_what_was_just_opened_without_it() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_secs(4), notepad));
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Local", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            // It does what it can with what it knows.
            _ if words(msg).is_some() => vec![(300, call("a", json!([{"action": "type", "text": "hej", "effect": "none"}])))],
            _ => vec![],
        }).await;
        write(&glide, "öppna anteckningar");
        until(|| pc.world().did == ["open notepad"]).await;
        write(&glide, "och skriv hej");
        when(&log, answered("a")).await;
        let all_ctx = told(&log);
        let lately = all_ctx.split("earlier conversation context").nth(1).unwrap_or_default().to_string();
        assert!(lately.contains("öppna anteckningar"), "typed {:?}, and all it heard was: {lately}", pc.world().typed);
        // In a conversation that has begun, it hears so with the next words.
        write(&glide, "skrolla ner");
        until(|| pc.world().did.iter().any(|did| did.starts_with("scroll"))).await;
        write(&glide, "vad ser du nu?");
        when(&log, |_, msg| words(msg).filter(|words| words.contains("vad ser du nu?")).map(drop)).await;
        assert!(told(&log).contains("asked glide itself for “skrolla ner”"), "{}", told(&log));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// “Type …” needs no AI, so Google has never heard what it is.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_glide_types_by_itself_stays_on_the_pc() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Secret", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(50, says("Ett tomt dokument."))],
            _ => vec![],
        }).await;
        for (secret, question) in [("type Kanelbulle7", "vad ser du?"), ("skriv ”Kanelbulle7”", "och vad ser du nu?")] {
            pc.world().typed.clear();
            write(&glide, secret);
            until(|| pc.world().typed.values().any(|typed| typed == "Kanelbulle7")).await;
            write(&glide, question);
            when(&log, |_, msg| words(msg).filter(|words| words.contains(question)).map(drop)).await;
            assert!(!told(&log).contains("kanelbulle"), "{}", told(&log));
        }
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_conversation_is_told_and_not_tried_again() {
        let (glide, ui, log) = glide_with_a_stand_in("Refused", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![(0, json!("1007"))],
            _ => vec![],
        }).await;
        write(&glide, "hello");
        when(&log, |_, msg| (msg == "hung up" || msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let events: Vec<UiEvent> = ui.try_iter().collect();
        assert!(events.iter().any(|e| matches!(e, UiEvent::Error(why) if why.contains("1007"))));
        assert!(events.iter().any(|e| matches!(e, UiEvent::Unfinished { begun: false, .. })));
        assert_eq!(log.lock().unwrap().iter().filter(|(_, _, m)| m.get("setup").is_some()).count(), 1);
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    // ------------------------------------------------------------ who has the turn

    /// Turn the microphone on, and wait until Google sees the screen.
    async fn listen(glide: &RuntimeHandle, log: &Log) {
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        when(log, |_, msg| is_a_picture(msg).then_some(())).await;
    }

    /// Say something for so long. The stand-in hears the words as they are.
    async fn say(glide: &RuntimeHandle, aloud: &str, ms: u64) {
        glide.person.voice.begins(Instant::now());
        glide.mic.send(MicEvent::LivePcm16(aloud.as_bytes().to_vec())).unwrap();
        tokio::time::sleep(Duration::from_millis(ms)).await;
        glide.person.voice.ends(Instant::now());
    }

    /// What the stand-in heard, when it was sound.
    fn sound(msg: &Value) -> Option<String> {
        use base64::Engine;
        let data = msg["realtimeInput"]["audio"]["data"].as_str()?;
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(data).ok()?).ok()
    }

    /// Google puts something into words.
    fn heard(text: &str) -> Value {
        json!({"serverContent": {"inputTranscription": {"text": text}}})
    }

    /// A piece of what the AI says, and the end of its turn.
    fn piece(text: &str) -> Value {
        json!({"serverContent": {"outputTranscription": {"text": text}}})
    }

    fn turn_over() -> Value {
        json!({"serverContent": {"turnComplete": true}})
    }

    /// What the bar has said, the newest last.
    fn bar(ui: &std::sync::mpsc::Receiver<UiEvent>) -> Vec<String> {
        ui.try_iter()
            .filter_map(|event| match event {
                UiEvent::Status { text, .. } => Some(text),
                UiEvent::Error(why) => Some(format!("ERROR {why}")),
                UiEvent::Unfinished { request, .. } => Some(format!("UNFINISHED {request}")),
                UiEvent::ReplyComplete(text) => Some(format!("REPLY {text}")),
                _ => None,
            })
            .collect()
    }

    /// What the window shows of the AI's answer in the end.
    fn shown_answer(ui: &std::sync::mpsc::Receiver<UiEvent>) -> String {
        ui.try_iter().fold(String::new(), |shown, event| match event {
            UiEvent::ReplyReset => String::new(),
            UiEvent::ReplyDelta(text) => shown + &text,
            _ => shown,
        })
    }

    /// Everything that was sent, in short.
    fn sent(log: &Log) -> Vec<String> {
        let log = log.lock().unwrap();
        let Some((start, ..)) = log.first() else { return vec![] };
        let short = |msg: &Value| match () {
            _ if msg.get("setup").is_some() => "setup".to_string(),
            _ if is_a_picture(msg) => words(msg).map_or("picture".into(), |words| format!("words {words} (and a picture)")),
            _ => sound(msg)
                .map(|sound| format!("sound {sound}"))
                .or(words(msg).map(|words| format!("words {words}")))
                .or(answer(msg).map(|(id, result)| format!("answer {id}: {result}")))
                .unwrap_or_else(|| msg.to_string()),
        };
        log.iter().map(|(at, n, msg)| format!("{:6} {n}: {}", (*at - *start).as_millis(), short(msg))).collect()
    }

    /// What Glide has done on the desktop, apart from bringing windows forward.
    fn done_on(pc: &Desktop) -> Vec<String> {
        pc.world().did.iter().filter(|did| !did.starts_with("forward")).cloned().collect()
    }

    /// “Öppna anteckningar och skriv hej.” Notepad is opened early, and the AI sees it in front
    /// when it begins to think. So it doesn't ask for it, and only writes.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_writes_in_what_was_opened_early() {
        use crate::made_up::Window;
        for comes_up in [300, 1500] {
            let pc = Desktop::default();
            let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
            pc.world().apps.insert("notepad".into(), (Duration::from_millis(comes_up), notepad));
            pc.world().leads_to = Some(Box::new(move |w, did| match did {
                "open notepad" => w.after(comes_up, |w| w.paint(0, [100, 100, 1500, 800], 60)),
                _ => w.paint(0, [200, 0, 300, 40], 90),
            }));
            let writes = json!([{"action": "press", "text": "ctrl+n", "effect": "none"}, {"action": "type", "text": "hej", "effect": "none"}]);
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("Early{comes_up}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                // They talk for 1.2 s, and the AI answers 2.5 s after that.
                _ if sound(msg).is_some() => vec![(2300, heard("Öppna anteckningar och skriv hej")), (3700, call("a", writes.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            until(|| glide_core::app_index::cached_app_count() > 0).await;
            // Whisper reads the beginning while they still talk.
            glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
            say(&glide, "öppna", 1200).await;
            let (_, result) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(pc.world().typed.get(&300).map(String::as_str), Some("hej"), "{comes_up}: {result} {:#?}", bar(&ui));
        }
    }

    /// A page to the left on the first screen, where every turn of the wheel shows something else.
    fn a_page() -> Desktop {
        let pc = Desktop::default();
        let mut shade = 60;
        pc.world().leads_to = Some(Box::new(move |w, did| if did.starts_with("scroll") {
            shade = if shade > 200 { 60 } else { shade + 20 };
            w.paint(0, [0, 100, 1300, 900], shade);
        }));
        pc
    }

    /// “Skrolla ner.” Glide does it while Google still waits for the rest, and what the AI asks for a second
    /// later isn't done once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_is_scrolled_while_they_talk_and_only_once() {
        let scroll = |dy: i32| json!({"action": "scroll", "dy": dy, "effect": "none"});
        let at = |x: f64| json!({"action": "scroll", "dy": 600, "x": x, "y": 500.0, "effect": "none"});
        let tab = || json!({"action": "press", "text": "tab", "effect": "none"});
        let pause = |words: &str| MicEvent::PausedWav(words.into());
        let talks = |words: &str| MicEvent::PartialWav(words.into());
        let was = "Scrolled down by 600, while the user was still talking";
        let had = "Glide had scrolled down by 600";
        for (n, (hears, asks, does, says)) in [
            (pause("Skrolla ner."), json!([scroll(600)]), vec!["scroll 600"], was),
            (talks("Skrolla ner och klicka på"), json!([scroll(600), tab()]), vec!["scroll 600", "press tab in 100"], was),
            // The AI wants more, less or something else.
            (pause("Skrolla ner."), json!([scroll(1500)]), vec!["scroll 600", "scroll 900"], "Scrolled down by 1500"),
            (pause("Skrolla ner."), json!([scroll(300), scroll(300), scroll(300)]), vec!["scroll 600", "scroll 300"], "Scrolled down by 300, while the user was still talking. Scrolled down by 300, while"),
            (pause("Skrolla ner."), json!([scroll(-600)]), vec!["scroll 600", "scroll -600"], had),
            (pause("Skrolla ner."), json!([tab()]), vec!["scroll 600", "press tab in 100"], had),
            // It points in that page, and in another list beside it.
            (pause("Skrolla ner."), json!([at(200.0)]), vec!["scroll 600"], was),
            (pause("Skrolla ner."), json!([at(950.0)]), vec!["scroll 600", "scroll 600"], had),
            // There is more to come.
            (talks("Skrolla ner."), json!([scroll(600)]), vec!["scroll 600"], "Scrolled down by 600"),
            (pause("Skrolla ner i listan."), json!([scroll(600)]), vec!["scroll 600"], "Scrolled down by 600"),
        ].into_iter().enumerate() {
            let pc = a_page();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("Scrolls{n}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(2300, heard("Skrolla ner")), (2600, call("a", asks.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            let early = matches!(does.len(), 2..) || says == was;
            glide.person.voice.begins(Instant::now());
            glide.mic.send(MicEvent::LivePcm16("skrolla".into())).unwrap();
            tokio::time::sleep(Duration::from_millis(700)).await;
            glide.mic.send(hears).unwrap();
            tokio::time::sleep(Duration::from_millis(900)).await;
            assert_eq!(done_on(&pc).len(), usize::from(early), "{n}: they still talk {:#?}", bar(&ui));
            glide.person.voice.ends(Instant::now());
            let (_, result) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), does, "{n}: {result}");
            assert!(result.contains(says), "{n}: {result}");
            assert_eq!(result.contains("still talking"), says != had && says.contains("while") || says == had, "{n}: {result}");
        }
    }

    /// In a live test in December 2026 the AI saw the page after it, and scrolled twice more for one “skrolla ner”.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_hears_what_was_scrolled_with_the_picture_of_it() {
        for all in [false, true] {
            let pc = a_page();
            let cfg = if all { sees_all(true) } else { quietly(true) };
            let (glide, _ui, log) = glide_on(pc.clone(), cfg, &format!("ScrollsTold{all}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(1700, heard("Skrolla ner")), (2300, says("Klart.")), (2400, json!({"serverContent": {"turnComplete": true}}))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
            say(&glide, "skrolla", 1300).await;
            tokio::time::sleep(Duration::from_millis(1700)).await;
            // Something new is in the next picture, and that is about something else.
            pc.world().paint(0, [2000, 1000, 400, 300], 120);
            say(&glide, "vad", 1000).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let with_pictures: Vec<String> = log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).map(|(_, _, msg)| parts(msg).find_map(|part| part["text"].as_str().map(str::to_string)).unwrap_or_default()).collect();
            let told: Vec<&String> = with_pictures.iter().filter(|words| words.contains("it went down by 600")).collect();
            assert_eq!(told.len(), 1, "{with_pictures:#?}");
            assert_eq!(told[0].contains("Screen 1 of 2, where the user works now:"), all, "{told:?}");
            assert!(!with_pictures.last().unwrap().contains("600"), "{with_pictures:#?}");
            assert_eq!(done_on(&pc), ["scroll 600"]);
        }
    }

    /// The AI gets the same answer and picture as after any other scroll. In a live test in December 2026 it heard that
    /// it “wasn't done again”, without a picture, and asked for it once more. If it does all the same, that is held back once,
    /// but only when the scroll was all that they asked for.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_scroll_is_not_asked_for_twice() {
        let scroll = || json!([{"action": "scroll", "dy": 600, "effect": "none"}]);
        let up = json!([{"action": "scroll", "dy": -600, "effect": "none"}]);
        for (n, (aloud, second, does)) in [
            ("Skrolla ner.", scroll(), vec!["scroll 600", "scroll 600"]),
            ("Skrolla ner.", up, vec!["scroll 600", "scroll -600", "scroll 600"]),
            ("Skrolla ner och leta upp priset.", scroll(), vec!["scroll 600", "scroll 600", "scroll 600"]),
        ].into_iter().enumerate() {
            let pc = a_page();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("ScrollsTwice{n}"), move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(1900, heard(aloud)), (2300, call("a", scroll()))],
                Some(("a", _)) => vec![(500, call("b", second.clone()))],
                // It stands by it.
                Some(("b", _)) => vec![(500, call("c", scroll()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
            say(&glide, "skrolla", 1300).await;
            let (at, first) = when(&log, answered("a")).await;
            let (_, held) = when(&log, answered("b")).await;
            when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(first.contains("Scrolled down by 600") && !first.contains("again"), "{n}: {first}");
            // The picture is right before the answer.
            let with_it = log.lock().unwrap().iter().any(|(sent, _, msg)| is_a_picture(msg) && *sent <= at && at - *sent < Duration::from_millis(100));
            assert!(with_it, "{n}: {:#?}", sent(&log));
            assert_eq!(held.contains("has been scrolled down once already"), does.len() == 2, "{n}: {held}");
            assert_eq!(done_on(&pc), does, "{n}: {:#?}", bar(&ui));
        }
    }

    /// “Skrolla ner och klicka på Spara.” In a live test in December 2026 the AI only said “förlåt, det blev fel”
    /// when Glide had scrolled, and never clicked.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_is_asked_once_for_what_it_forgot() {
        for (n, (aloud, answers, asks)) in [
            ("Skrolla ner och klicka på Spara.", "Förlåt, det blev fel. Jag fixar det.", true),
            ("Skrolla ner och klicka på Spara.", "Vilken av dem menar du?", false),
            ("Skrolla ner och läs upp det.", "Där står det tolv.", false),
            ("Skrolla ner.", "Klart.", false),
        ].into_iter().enumerate() {
            let pc = a_page();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("ScrollsRest{n}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(1900, heard(aloud)), (2300, piece(answers)), (2500, json!({"serverContent": {"turnComplete": true}}))],
                _ if words(msg).is_some_and(|w| w.contains("isn’t done yet")) => vec![(300, piece("Det gick inte.")), (500, json!({"serverContent": {"turnComplete": true}}))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
            say(&glide, "skrolla", 1300).await;
            tokio::time::sleep(Duration::from_millis(3200)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let asked = log.lock().unwrap().iter().filter(|(_, _, msg)| words(msg).is_some_and(|w| w.contains("“klicka på Spara.” isn’t done yet"))).count();
            assert_eq!(asked, usize::from(asks), "{n}: {:#?} {:#?}", sent(&log), bar(&ui));
        }
    }

    /// “Klicka på Kunder.” Glide does it while Google still waits for the rest, when there is only one and it surely only
    /// shows something. What the AI asks for a second later isn't done once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_is_clicked_while_they_talk_and_only_once() {
        use crate::made_up::{found, that_is};
        use crate::servers::{Answer, FoundControl, How};
        let click = |target: &str| json!({"action": "click", "target": target, "x": 200, "y": 200, "effect": "none"});
        let tab = || json!({"action": "press", "text": "tab", "effect": "none"});
        let pause = |words: &str| MicEvent::PausedWav(words.into());
        let talks = |words: &str| MicEvent::PartialWav(words.into());
        let (once, was, had) = ("click 400,300", "Clicked “kunder”, while the user was still talking", "Glide had clicked “kunder”");
        let tabs = "press tab in 100";
        let all = [
            (pause("Klicka på Kunder."), json!([click("Kunder")]), true, vec![once], was),
            (pause("Klicka på Kunder."), json!([click("Kunder"), tab()]), true, vec![once, tabs], was),
            (talks("Klicka på Kunder och tryck"), json!([click("länken Kunder"), tab()]), true, vec![once, tabs], was),
            // It wants something else, or a second one of them.
            (pause("Klicka på Kunder."), json!([tab()]), true, vec![once, tabs], had),
            (pause("Klicka på Kunder."), json!([click("Kunder"), click("Kunder")]), true, vec![once, once], was),
            // There may be more to come, or somebody has to be asked, or look first.
            (talks("Klicka på Kunder."), json!([tab()]), false, vec![tabs], ""),
            (pause("Klicka på Skicka."), json!([tab()]), false, vec![tabs], ""),
            (pause("Klicka på Order."), json!([tab()]), false, vec![tabs], ""),
            (pause("Klicka på Nyhetsbrev."), json!([tab()]), false, vec![tabs], ""),
            (pause("Klicka på Nästa."), json!([tab()]), false, vec![tabs], ""),
        ];
        let one = |(n, (hears, asks, early, does, says)): (usize, (MicEvent, Value, bool, Vec<&'static str>, &'static str))| async move {
            let pc = Desktop::default();
            let mut shade = 60;
            pc.world().leads_to = Some(Box::new(move |w, did| if did.starts_with("click") {
                shade += 40;
                w.paint(0, [0, 100, 1300, 900], shade);
            }));
            pc.world().names.insert((400, 300), "Kunder");
            pc.world().finds = Some(Box::new(|words, _, _| {
                let there = found(How::Name, words, (400, 300));
                match words.to_lowercase().as_str() {
                    "nyhetsbrev" => that_is(false, there),
                    "nästa" => Answer { found: there.found.map(|it| FoundControl { grey: true, ..it }), ..Default::default() },
                    "order" => Answer { several: 2, ..Default::default() },
                    _ => there,
                }
            }));
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("ClicksEarly{n}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(3300, heard("Klicka på Kunder")), (3600, call("a", asks.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            glide.person.voice.begins(Instant::now());
            glide.mic.send(MicEvent::LivePcm16("klicka".into())).unwrap();
            tokio::time::sleep(Duration::from_millis(700)).await;
            glide.mic.send(hears).unwrap();
            tokio::time::sleep(Duration::from_millis(900)).await;
            assert_eq!(done_on(&pc).len(), usize::from(early), "{n}: they still talk {:#?}", bar(&ui));
            glide.person.voice.ends(Instant::now());
            let (_, result) = when(&log, answered("a")).await;
            let told = labels(&log).iter().filter(|label| label.contains("asked to click “kunder”, and Glide did that")).count();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), does, "{n}: {result}");
            assert!(result.contains(says), "{n}: {result}");
            assert_eq!((told, result.contains("still talking")), (usize::from(early), early), "{n}: {result} {:#?}", labels(&log));
        };
        futures_util::future::join_all(all.into_iter().enumerate().map(one)).await;
    }

    /// Someone who has just clicked needs the screen as it is. And someone who wants to be asked about every click is.
    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_clicked_early_that_somebody_may_mind() {
        use crate::{made_up::found, servers::How};
        for name in ["ClicksHand", "ClicksAsk"] {
            let pc = Desktop::default();
            let review = if name == "ClicksAsk" { crate::config::ReviewMode::All } else { crate::config::ReviewMode::Matters };
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig { review, ..quietly(false) }, name, |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ => vec![],
            }).await;
            pc.world().names.insert((400, 300), "Kunder");
        pc.world().finds = Some(Box::new(|words, _, _| found(How::Name, words, (400, 300))));
            listen(&glide, &log).await;
            if name == "ClicksHand" {
                pc.world().person_presses();
            }
            glide.mic.send(MicEvent::PausedWav("Klicka på Lager.".into())).unwrap();
            say(&glide, "klicka", 1500).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(done_on(&pc).is_empty(), "{name}: {:?}", done_on(&pc));
        }
    }

    /// Two short sentences, and the AI asks for both at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_and_a_scroll_are_both_counted_off() {
        use crate::{made_up::found, servers::How};
        let pc = a_page();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "ClicksScrolls", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("skrolla") => vec![(2500, call("a", json!([{"action": "click", "target": "Kunder", "x": 200, "y": 200, "effect": "none"}, {"action": "scroll", "dy": 600, "effect": "none"}])))],
            _ => vec![],
        }).await;
        pc.world().names.insert((400, 300), "Kunder");
        pc.world().finds = Some(Box::new(|words, _, _| found(How::Name, words, (400, 300))));
        listen(&glide, &log).await;
        glide.mic.send(MicEvent::PausedWav("Klicka på Kunder.".into())).unwrap();
        say(&glide, "klicka", 2500).await;
        glide.mic.send(MicEvent::LiveSentenceEnd).unwrap();
        glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
        say(&glide, "skrolla", 1000).await;
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 400,300", "scroll 600"], "{result}");
        assert!(result.contains("Clicked “kunder”, while") && result.contains("Scrolled down by 600, while"), "{result}");
    }

    /// Whisper hears a name far better when it has seen it. It only reads the last of a long hint.
    #[test]
    fn the_names_on_the_screen_help_whisper() {
        assert_eq!(hint_with(&[], "sv"), early_hint("sv"));
        let names: Vec<String> = ["Kunder", "kunder", "Läs mer", "Filen är sparad i molnet nu", "3", "Hej, du", "Inkorg (3)", "Arkiv"].map(String::from).into();
        let hint = hint_with(&names, "sv");
        assert_eq!(hint, format!("Klicka på rutan, Kunder, Läs mer, Arkiv. {}", early_hint("sv")));
        assert!(hint_with(&names, "en").starts_with("Click on the box, Kunder, "));
        let many: Vec<String> = (0..200).map(|n| format!("Knapp{}", "abcdefghij".chars().cycle().skip(n).take(4 + n % 9).collect::<String>())).collect();
        assert!(hint_with(&many, "sv").split_whitespace().count() < 80);
        // When it gives it back, nobody has said anything.
        for paused in [false, true] {
            assert!(early_for_live(&hint, &quietly(true), paused).is_none());
            assert!(early_for_live("Klicka på rutan.", &quietly(true), paused).is_none());
        }
    }

    /// Nothing moved, so there may be something else to scroll, and the AI has to find it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_scroll_that_moved_nothing_is_left_to_the_ai() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "ScrollsNothing", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(3300, heard("Skrolla ner")), (3600, call("a", json!([{"action": "scroll", "dy": 600, "effect": "none"}])))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
        say(&glide, "skrolla", 2000).await;
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["scroll 600", "scroll 600"], "{result}");
        assert!(!result.contains("still talking"), "{result}");
    }

    /// Whisper reads all of the sentence each time, also when Google has put the first half into words. And each
    /// new sentence is one of its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_sentence_scrolls_once() {
        let pc = a_page();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "ScrollsOnce", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("skrolla") => vec![(900, heard("Skrolla ner"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        let hears = |words: &str| glide.mic.send(MicEvent::PausedWav(words.into())).unwrap();
        hears("Skrolla ner.");
        say(&glide, "skrolla", 1500).await;
        hears("Skrolla ner och sen upp.");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(done_on(&pc), ["scroll 600"]);
        glide.mic.send(MicEvent::LiveSentenceEnd).unwrap();
        hears("Skrolla ner lite.");
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(done_on(&pc), ["scroll 600", "scroll 200"]);
        // The microphone is turned off before that one is over, and then on again.
        for _ in 0..2 {
            glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        glide.mic.send(MicEvent::PausedWav("Skrolla upp.".into())).unwrap();
        tokio::time::sleep(Duration::from_millis(800)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["scroll 600", "scroll 200", "scroll -600"]);
    }

    /// “Skrolla ner”, and a moment later “skrolla ner lite”. The AI answers both at once, or stops counting
    /// on it when it has had its turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_scrolled_is_counted_off_together_and_not_for_ever() {
        for (name, over, does) in [("ScrollsBoth", false, 2), ("ScrollsLater", true, 3)] {
            let pc = a_page();
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("lite") => {
                    let asks = call("a", json!([{"action": "scroll", "dy": 800, "effect": "none"}]));
                    let ends = over.then(|| (1600, json!({"serverContent": {"turnComplete": true}})));
                    ends.into_iter().chain([(2200, asks)]).collect()
                }
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
            say(&glide, "skrolla", 900).await;
            glide.mic.send(MicEvent::LiveSentenceEnd).unwrap();
            glide.mic.send(MicEvent::PausedWav("Skrolla ner lite.".into())).unwrap();
            say(&glide, "lite", 900).await;
            let (_, result) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), does, "{name}: {result} {:?}", done_on(&pc));
        }
    }

    /// Someone who has just clicked needs the page as it is, and nothing is done after Stop.
    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_scrolls_under_the_hands_of_someone() {
        for name in ["ScrollsClick", "ScrollsStop"] {
            let pc = a_page();
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            match name {
                "ScrollsClick" => pc.world().person_presses(),
                _ => glide.cmd_tx.send(AppCommand::StopAll).unwrap(),
            }
            glide.mic.send(MicEvent::PausedWav("Skrolla ner.".into())).unwrap();
            say(&glide, "skrolla", 1500).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(done_on(&pc).is_empty(), "{name}: {:?}", done_on(&pc));
        }
    }

    /// Google heard “ljudspelaren” for “Ljudinspelaren”, and the AI opened Spotify. That really
    /// happened. Now it hears what there is before anything is opened, and decides.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_heard_wrong_is_told_before_something_else_is_opened() {
        use crate::made_up::Window;
        for (aloud, then) in [(true, "Ljudinspelaren"), (true, "spotify"), (false, "Ljudinspelaren"), (false, "spotify")] {
            let pc = Desktop::default();
            for (id, name) in [(300, "spotify"), (400, "Ljudinspelaren")] {
                let its = Window { id, app: "app.exe", pid: 1000 + id as u32, screen: 0, field: None };
                pc.world().apps.insert(name.into(), (Duration::from_millis(50), its));
            }
            pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
            let opens = |app: &str| json!([{"action": "open", "text": app, "effect": "none"}]);
            let mut second = Some(opens(then));
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("Misheard{aloud}{then}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(1200, heard("Öppna ljudspelaren.")), (1500, call("a", opens("spotify")))],
                _ if words(msg).is_some() => vec![(300, call("a", opens("spotify")))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => second.take().map(|steps| (900, call("b", steps))).into_iter().collect(),
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            if aloud {
                listen(&glide, &log).await;
                say(&glide, "öppna", 700).await;
            } else {
                write(&glide, "Kan du öppna ljudspelaren åt mig?");
            }
            let (_, first) = when(&log, answered("a")).await;
            let (_, result) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(first.contains("asked for “ljudspelaren”") && first.contains("called “Ljudinspelaren”"), "{aloud}: {first} {:#?}", bar(&ui));
            assert_eq!(done_on(&pc), [format!("open {then}")], "{aloud}: {result}");
        }
    }

    /// It heard that about Spotify, and guessed at Media Player then, which came up. That really happened, too.
    #[tokio::test(flavor = "multi_thread")]
    async fn each_new_guess_at_a_name_that_was_heard_wrong_is_told() {
        use crate::made_up::Window;
        for (n, (guesses, opened)) in [
            (["spotify", "Media Player", "Ljudinspelaren"], "Ljudinspelaren"),
            // It stands by it.
            (["spotify", "Media Player", "media player"], "media player"),
        ].into_iter().enumerate() {
            let pc = Desktop::default();
            for (i, name) in ["spotify", "Media Player", "media player", "Ljudinspelaren"].into_iter().enumerate() {
                let its = Window { id: 300 + i as u64, app: "app.exe", pid: 1300 + i as u32, screen: 0, field: None };
                pc.world().apps.insert(name.into(), (Duration::from_millis(50), its));
            }
            pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
            let opens = |id: &str, app: &str| call(id, json!([{"action": "open", "text": app, "effect": "none"}]));
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("MisheardGuesses{n}"), move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(1200, heard("Öppna ljudspelaren.")), (1500, opens("a", guesses[0]))],
                Some(("a", _)) => vec![(900, opens("b", guesses[1]))],
                Some(("b", _)) => vec![(900, opens("c", guesses[2]))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "öppna", 700).await;
            let (_, second) = when(&log, answered("b")).await;
            let (_, last) = when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(second.contains("called “Ljudinspelaren”"), "{second} {:#?}", bar(&ui));
            assert_eq!(done_on(&pc), [format!("open {opened}")], "{last}");
        }
    }

    /// They answer the AI's question, or it insists before Google has put all of the sentence into
    /// words. What was asked for before that isn't told once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_heard_wrong_is_never_told_twice() {
        use crate::made_up::Window;
        for (name, between) in [("MisheardAnswer", false), ("MisheardPieces", true)] {
            let pc = Desktop::default();
            let spotify = Window { id: 300, app: "spotify.exe", pid: 1300, screen: 0, field: None };
            pc.world().apps.insert("spotify".into(), (Duration::from_millis(20), spotify));
            pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
            let opens = json!([{"action": "open", "text": "spotify", "effect": "none"}]);
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("öppna") if between => vec![(1200, heard("Öppna ljudspelaren")), (1250, call("a", opens.clone())), (1750, heard(" och spela något lugnt."))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") && between => vec![(1200, call("b", opens.clone()))],
                Some("öppna") => vec![(1200, heard("Öppna ljudspelaren.")), (1500, says("Menar du Ljudinspelaren eller Spotify?"))],
                // This call comes before its words.
                Some("spotify") => vec![(1150, call("b", opens.clone())), (1300, heard("Jag menar Spotify."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "öppna", 700).await;
            if !between {
                until(|| shown_answer(&ui).contains("Menar du")).await;
                tokio::time::sleep(Duration::from_millis(1500)).await;
                say(&glide, "spotify", 700).await;
            }
            let (_, result) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["open spotify"], "{name}: {result} {:#?}", sent(&log));
        }
    }

    /// The call comes just before the words that led to it, or the AI sends it once more before it can
    /// have read the answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_heard_wrong_is_told_whenever_the_call_comes() {
        use crate::made_up::Window;
        for (name, again) in [("MisheardFirst", false), ("MisheardAgain", true)] {
            let pc = Desktop::default();
            let spotify = Window { id: 300, app: "spotify.exe", pid: 1300, screen: 0, field: None };
            pc.world().apps.insert("spotify".into(), (Duration::from_millis(500), spotify));
            pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
            let opens = json!([{"action": "open", "text": "spotify", "effect": "none"}]);
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() && again => vec![(1200, heard("Öppna ljudspelaren.")), (1300, call("a", opens.clone()))],
                _ if sound(msg).is_some() => vec![(1200, call("a", opens.clone())), (1300, heard("Öppna ljudspelaren."))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") && again => vec![(60, call("b", opens.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "öppna", 700).await;
            let (_, first) = when(&log, answered("a")).await;
            if again {
                let (_, second) = when(&log, answered("b")).await;
                assert!(second.contains("before you could know"), "{second}");
            }
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(first.contains("called “Ljudinspelaren”") && done_on(&pc).is_empty(), "{name}: {first} {:?}", done_on(&pc));
        }
    }

    /// The AI asks for an app and for what to write in it in two calls at once. The app isn't opened,
    /// since the name was heard wrong or there is no such app, and their own letter is in front.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_meant_for_an_app_is_never_written_in_another_window() {
        for (name, app) in [("NotOpened0", "spotify"), ("NotOpened1", "spotifi")] {
            let pc = Desktop::default();
            let spotify = crate::made_up::Window { id: 300, app: "spotify.exe", pid: 1300, screen: 0, field: None };
            pc.world().apps.insert("spotify".into(), (Duration::from_millis(50), spotify));
            pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
            let both = json!({"toolCall": {"functionCalls": [
                {"id": "a", "name": "desktop", "args": {"steps": [{"action": "open", "text": app, "effect": "none"}]}},
                {"id": "b", "name": "desktop", "args": {"steps": [{"action": "type", "text": "abba", "effect": "none"}]}},
            ]}});
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(700, both.clone())],
                _ => vec![],
            }).await;
            write(&glide, "Öppna ljudspelaren och skriv abba");
            let (_, second) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(pc.world().typed.is_empty() && second.contains("wasn’t opened"), "{:?} {second}", pc.world().typed);
        }
    }

    /// Word takes a while to come up, and they ask for something else meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_heard_wrong_while_another_app_opens_is_told_too() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        for (id, name, ms) in [(200, "word", 6000), (300, "spotify", 20)] {
            let its = Window { id, app: "app.exe", pid: 1000 + id as u32, screen: 0, field: None };
            pc.world().apps.insert(name.into(), (Duration::from_millis(ms), its));
        }
        pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
        let opens = |app: &str| json!([{"action": "open", "text": app, "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "MisheardMeanwhile", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("word") => vec![(1200, heard("Öppna Word.")), (1400, call("a", opens("word")))],
            Some("öppna") => vec![(1200, heard("Öppna ljudspelaren.")), (2200, call("b", opens("spotify")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "word", 700).await;
        until(|| done_on(&pc) == ["open word"]).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        say(&glide, "öppna", 700).await;
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(result.contains("called “Ljudinspelaren”") && done_on(&pc) == ["open word"], "{result} {:?}", done_on(&pc));
    }

    /// Whisper heard the name right, and the app was opened early. Google heard it wrong, and the AI goes
    /// on with the next app.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_heard_wrong_doesnt_matter_when_the_right_app_is_open() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        for (id, name) in [(300, "ljudinspelaren"), (400, "calculator")] {
            let its = Window { id, app: "app.exe", pid: 1000 + id as u32, screen: 0, field: None };
            pc.world().apps.insert(name.into(), (Duration::from_millis(200), its));
        }
        pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
        let next = json!([{"action": "open", "text": "calculator", "effect": "none"}]);
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "MisheardEarly", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(2300, heard("Öppna ljudspelaren och kalkylatorn.")), (2900, call("a", next.clone()))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        glide.mic.send(MicEvent::PartialWav("Öppna ljudinspelaren och kalk".into())).unwrap();
        say(&glide, "öppna", 1200).await;
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).last().map(String::as_str), Some("open calculator"), "{:?} {result} {:#?}", done_on(&pc), bar(&ui));
    }

    /// The line breaks just after the words, and the AI guesses in the new connection instead.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_that_was_heard_wrong_is_known_in_a_new_connection_too() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let spotify = Window { id: 300, app: "spotify.exe", pid: 1300, screen: 0, field: None };
        pc.world().apps.insert("spotify".into(), (Duration::from_millis(50), spotify));
        pc.world().almost = Some(("ljudspelaren", "Ljudinspelaren"));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "MisheardBreaks", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() && n == 0 => vec![(900, heard("Öppna ljudspelaren.")), (1000, json!("1011"))],
            _ if words(msg).is_some() && n == 1 => vec![(300, call("a", json!([{"action": "open", "text": "spotify", "effect": "none"}])))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "öppna", 700).await;
        let (_, first) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(first.contains("called “Ljudinspelaren”") && done_on(&pc).is_empty(), "{first} {:#?}", sent(&log));
    }

    /// Someone holds the shortcut and talks. What they ask for comes forward in the middle of the
    /// sentence, and not when they let go.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_comes_forward_while_they_still_hold_the_shortcut() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(200), notepad));
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "Holds", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        glide.person.shortcut.store(true, Ordering::SeqCst);
        glide.cmd_tx.send(AppCommand::Talk(true)).unwrap();
        when(&log, |_, msg| is_a_picture(msg).then_some(())).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
        until(|| pc.active_window() == 300).await;
        let holds = glide.person.shortcut.load(Ordering::SeqCst);
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(holds, "{:#?}", bar(&ui));
    }

    /// A PC with a chat, where Word takes `ms` to come up. Ctrl+N makes something new in the
    /// window in front, whichever that is.
    fn with_a_chat(ms: u64, chat_on: usize, meanwhile: impl Fn(&mut crate::made_up::World) + Send + 'static) -> Desktop {
        use crate::made_up::Window;
        let window = |id, app, screen| Window { id, app, pid: 1000 + id as u32, screen, field: Some(("text", true)) };
        let pc = Desktop::default();
        pc.world().windows = vec![window(100, "letter.exe", 0), window(200, "chat.exe", chat_on)];
        pc.world().apps.insert("word".into(), (Duration::from_millis(ms), window(300, "word.exe", 0)));
        pc.world().leads_to = Some(Box::new(move |w, did| match did {
            "open word" if w.did.iter().filter(|did| *did == "open word").count() == 1 => meanwhile(w),
            did if did.starts_with("press ctrl+n") => {
                let (id, screen) = (w.windows[0].id, w.windows[0].screen);
                w.windows[0].field = Some(("something new", true));
                w.paint(screen, [200, if id == 200 { 300 } else { 0 }, 300, 40], 90);
            }
            _ => {}
        }));
        pc
    }

    const TO_ANNA: &str = "Hej Anna! Vi ses på fredag klockan tre.";

    fn opens_and_writes(open: bool) -> Value {
        let steps = [
            json!({"action": "open", "text": "word", "effect": "none"}),
            json!({"action": "press", "text": "ctrl+n", "effect": "none"}),
            json!({"action": "type", "text": TO_ANNA, "effect": "none"}),
        ];
        Value::from(steps[usize::from(!open)..].to_vec())
    }

    /// “Öppna Word och skriv ett brev till Anna.” While Word is loading, the person answers a
    /// chat. Word comes up over it, and they click in the chat again to finish. The AI sees the
    /// chat in front, so it asks for Word once more before it writes, and does as it's told.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_letter_never_ends_up_in_the_chat_that_they_went_back_to() {
        for (name, chat_on, aloud) in [("ChatThere", 1, false), ("ChatHere", 0, false), ("ChatAloud", 0, true)] {
            let goes_back = |w: &mut crate::made_up::World| {
                w.person_presses();
                w.bring_id(200);
            };
            let pc = with_a_chat(1500, chat_on, move |w| {
                w.after(500, goes_back);
                w.after(1700, goes_back);
            });
            let mut calls = 0;
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(800, call("0", opens_and_writes(true)))],
                _ if sound(msg).is_some() => vec![(1700, call("0", opens_and_writes(true))), (1720, heard("Öppna Word och skriv ett brev till Anna"))],
                Some((_, result)) if result.contains("Typed") || calls > 5 => vec![(300, says("Klart."))],
                Some((_, result)) => {
                    calls += 1;
                    vec![(1200, call(&calls.to_string(), opens_and_writes(!result.contains("send only the rest"))))]
                }
                None => vec![],
            }).await;
            if aloud {
                listen(&glide, &log).await;
                say(&glide, "brev", 1000).await;
            } else {
                write(&glide, "öppna word och skriv ett brev till Anna");
            }
            until(|| pc.world().typed.values().any(|typed| typed == TO_ANNA)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(!pc.world().typed.contains_key(&200), "{name}: the chat got the letter: {:#?} {:#?}", sent(&log), bar(&ui));
        }
    }

    /// The same, when the AI first only opens Word, and the person goes back to the chat a moment
    /// after it has come up.
    #[tokio::test(flavor = "multi_thread")]
    async fn nor_when_they_go_back_to_it_a_moment_later() {
        let pc = with_a_chat(300, 0, |w| {
            w.after(300, |w| w.paint(0, [100, 100, 1500, 800], 60));
            w.after(2200, |w| {
                w.person_presses();
                w.bring_id(200);
                w.paint(0, [300, 200, 1700, 1000], 150);
            });
        });
        let mut calls = 0;
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "ChatLater", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![
                (1700, call("0", json!([{"action": "open", "text": "word", "effect": "none"}]))),
                (1720, heard("Öppna Word och skriv ett brev till Anna")),
            ],
            Some((_, result)) if result.contains("Typed") || calls > 5 => vec![(300, says("Klart."))],
            Some((id, result)) => {
                calls += 1;
                // The picture that it plans the letter from has the chat in front.
                let at = if id == "0" { 4000 } else { 1200 };
                vec![(at, call(&calls.to_string(), opens_and_writes(!result.contains("send only the rest"))))]
            }
            None => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "brev", 1000).await;
        until(|| pc.world().typed.values().any(|typed| typed == TO_ANNA)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!pc.world().typed.contains_key(&200), "the chat got the letter: {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Someone writes what to do while Glide listens, and says something to a colleague when it's
    /// done but the AI hasn't said so yet. The AI knows that those words weren't for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_letter_isnt_written_twice_because_someone_talks_in_the_room() {
        // The line may break then, too.
        for breaks in [false, true] {
            a_letter_isnt_written_twice(breaks).await;
        }
    }

    async fn a_letter_isnt_written_twice(breaks: bool) {
        let pc = Desktop::default();
        let write_it = json!([{"action": "type", "text": "Hej Anna! Vi ses på fredag.", "effect": "none"}]);
        let mut calls = 0;
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("T3Room{breaks}"), move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some_and(|w| w.contains("was renewed")) => vec![(400, turn_over())],
            // It does as it's told.
            _ if words(msg).is_some_and(|w| w.contains("skriv till Anna") || w.contains("Nothing has happened yet")) => {
                calls += 1;
                vec![(400, call(&format!("c{calls}"), write_it.clone()))]
            }
            _ if words(msg).is_some() => vec![(400, says("Brevet är klart."))],
            // The voice cuts it off, and it has nothing to say to those words.
            _ if sound(msg).is_some() => vec![
                (200, json!({"serverContent": {"interrupted": true}})),
                (210, turn_over()),
                (1700, heard("Hur var helgen?")),
                (2300, if breaks { json!("1011") } else { turn_over() }),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        write(&glide, "skriv till Anna att vi ses på fredag");
        when(&log, answered("c1")).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        say(&glide, "helg", 900).await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().typed.get(&100).map(String::as_str), Some("Hej Anna! Vi ses på fredag."), "{:#?} {:#?}", sent(&log), bar(&ui));
        assert!(!told(&log).contains("nothing has happened yet"), "{:#?}", sent(&log));
    }

    /// Glide looks for the button, and the AI asks for the same click once more in other words.
    /// Then the person takes over with a built-in command, which ends the first click.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_that_someone_ends_in_writing_isnt_done_by_its_repeat() {
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, _| {
            std::thread::sleep(Duration::from_millis(900));
            crate::made_up::found(crate::servers::How::Name, words, at.unwrap_or_default())
        }));
        let send = |reason: &str| json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "none", "reason": reason}]);
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "T3Repeat", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(0, call("a", send("Send it"))), (500, call("b", send("Sending the mail")))],
            _ => vec![],
        }).await;
        write(&glide, "svara Anna att jag kommer");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        write(&glide, "ångra");
        let (_, result) = when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press primary+z in 100"], "{result} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// The AI has gone to the other screen and says a few words. Someone coughs before its next
    /// call, and every big window has “Stäng” in the same corner.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_after_a_few_words_leaves_the_ai_on_its_screen() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "T3Screen", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![
                (1700, heard("Stäng fönstret på den andra skärmen")),
                (1710, call("a", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}]))),
            ],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                (300, says("Jag stänger det.")),
                (2600, call("b", json!([{"action": "click", "target": "Stäng", "x": 988, "y": 14, "effect": "none"}]))),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stäng", 900).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        glide.person.voice.begins(Instant::now());
        tokio::time::sleep(Duration::from_millis(300)).await;
        glide.person.voice.ends(Instant::now());
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // On screen 2, which is to the right of the first one.
        assert_eq!(done_on(&pc), ["click 4457,110"], "{result} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Someone asks for one small thing after the other, for a long time. Google sends the words
    /// just after the call that they led to.
    #[tokio::test(flavor = "multi_thread")]
    async fn rounds_of_earlier_requests_dont_count() {
        let mut n = 0;
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "T3Rounds", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => {
                n += 1;
                vec![(300, call(&format!("c{n}"), json!([{"action": "press", "text": "tab", "effect": "none"}]))), (340, heard("Gå till nästa fält"))]
            }
            _ if answer(msg).is_some() => vec![(50, says("Klart."))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        for n in 1..=21 {
            say(&glide, "nästa fält", 200).await;
            let id = format!("c{n}");
            let (_, result) = when(&log, |_, msg| answer(msg).filter(|(i, _)| *i == id).map(|(_, r)| r.to_string())).await;
            assert!(!result.contains("pauses after"), "request {n}, with one round each: {result} {:?}", bar(&ui).last());
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The AI asks for the same click once more while the question about the first one is up. The
    /// person says yes aloud and presses Allow, or only coughs and presses it.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_mail_is_asked_about_once() {
        for (name, aloud) in [("T3OnceYes", "ja"), ("T3OnceCough", "host")] {
            let pc = Desktop::default();
            // The mail takes a moment to leave the screen.
            pc.world().leads_to = Some(Box::new(|w, _| {
                let shade = 40 + (w.did.len() as u8) * 50;
                w.after(700, move |w| w.paint(0, [300, 300, 900, 300], shade));
            }));
            let send = |reason: &str| json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send", "reason": reason}]);
            let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("skicka") => vec![(1500, heard("Skicka mejlet")), (1510, call("a", send("Send it"))), (2200, call("b", send("Sending the mail")))],
                Some("ja") => vec![(1200, heard("Ja"))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "skicka", 700).await;
            let (began, mut questions) = (Instant::now(), 0);
            while began.elapsed() < Duration::from_secs(7) {
                let question = ui.try_iter().find_map(|event| if let UiEvent::ApprovalNeeded(question) = event { Some(question) } else { None });
                if let Some(question) = question {
                    questions += 1;
                    tokio::time::sleep(Duration::from_millis(900)).await;
                    say(&glide, aloud, 300).await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let _ = question.reply.send(true);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!((questions, done_on(&pc).len()), (1, 1), "“{aloud}”: {:?} {:#?}", done_on(&pc), sent(&log));
        }
    }

    /// Google sends a sentence a word or two at a time, and each piece begins with a space.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_piece_is_never_taken_for_all_of_the_sentence() {
        let mut wrong = vec![];
        for (name, pieces, stops) in [
            ("T3Whole1", vec!["Klicka på Avbryt."], false),
            ("T3Cancel1", vec!["Klicka på", " Avbryt."], false),
            ("T3Cancel2", vec!["Click", " Cancel."], false),
            ("T3Cancel3", vec!["Be henne", " sluta"], false),
            ("T3Cancel4", vec!["Klicka på ", "Avbryt."], false),
            ("T3Cancel5", vec![" Klicka", " på", " Avbryt."], false),
            ("T3Whole2", vec!["Klicka två gånger på filen"], false),
            ("T3Twice", vec!["Klicka två", " gånger på filen"], false),
            ("T3Music", vec!["Stoppa", " musiken"], false),
            ("T3Stop1", vec!["Skriv till Anna,", " nej,", " stopp!"], true),
            ("T3Stop2", vec!["Skriv till Anna.", " Stopp!"], true),
            ("T3Stop3", vec!["Skriv till Anna", "Stopp"], true),
            ("T3Stop4", vec![" Stopp", "."], true),
            ("T3Stop5", vec!["Nej", " stopp"], true),
        ] {
            let of = pieces.clone();
            let cfg = AppConfig { language: crate::config::Language::Sv, ..quietly(true) };
            let (glide, ui, log) = glide_on(Desktop::default(), cfg, name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => pieces.iter().enumerate().map(|(i, piece)| (300 + i as u64 * 40, heard(piece))).collect(),
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "klicka", 200).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            if bar(&ui).iter().any(|s| s.starts_with("Stopped.")) != stops {
                wrong.push(format!("{of:?} should {}stop Glide", if stops { "" } else { "not " }));
            }
            wrong.extend(sent(&log).iter().find(|s| s.contains("is for you")).map(|told| format!("{of:?}: {told}")));
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Someone asks for something long aloud and coughs while the AI thinks. It's told to go on
    /// the first time, but not the second, and not when it hasn't asked for anything yet.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_never_ends_what_was_asked_for() {
        let cough = |at: u64| vec![
            (at, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
            (at + 60, json!({"serverContent": {"interrupted": true}})),
            (at + 120, turn_over()),
            (at + 400, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
        ];
        let mut wrong = vec![];
        for (name, early, coughs) in [("T3Coughs", false, 2), ("T3First", true, 1)] {
            let mut next = 0;
            let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() && early => std::iter::once((300, heard("Fyll i formuläret"))).chain(cough(700)).collect(),
                _ if answer(msg).is_some_and(|(id, _)| id == "n1" || id == "n3") => cough(200),
                // Otherwise it goes on with the next field.
                _ if answer(msg).is_some() || words(msg).is_some() || sound(msg).is_some() => {
                    next += 1;
                    vec![(300, heard("Fyll i formuläret")), (340, call(&format!("n{next}"), json!([{"action": "press", "text": format!("f{next}"), "effect": "none"}])))]
                        .split_off(usize::from(sound(msg).is_none()))
                }
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            if !early {
                when(&log, answered("n3")).await;
            }
            tokio::time::sleep(Duration::from_secs(8)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let told = sent(&log).iter().filter(|s| s.contains(" words ")).count();
            if told != coughs {
                wrong.push(format!("{coughs} coughs, and the AI was told to go on {told} times: {:#?} {:?}", sent(&log), bar(&ui).last()));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Google says goodbye while the AI answers aloud. All of the answer has come, and only the
    /// loudspeaker isn't at the end of it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_finished_answer_isnt_asked_for_once_more() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "T3Finished", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![
                (0, json!({"goAway": {"timeLeft": "50s"}})),
                (300, heard("Vad är klockan i Tokyo?")),
                (600, piece("Klockan i Tokyo är kvart över tre på natten, ")),
                (900, piece("så det är nog bäst att vänta med att ringa till i morgon.")),
                (950, json!({"serverContent": {"generationComplete": true}})),
                (7000, turn_over()),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "tid", 200).await;
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let again: Vec<String> = log.lock().unwrap().iter().filter(|(_, n, _)| *n == 1).filter_map(|(_, _, msg)| words(msg).map(str::to_string)).collect();
        assert!(again.is_empty(), "{again:?} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// The AI says a few words when it hears what came of its first steps, and the line breaks
    /// before it asks for the next ones.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_isnt_forgotten_when_the_line_breaks_between_two_turns() {
        let mut wrong = vec![];
        for (name, aloud) in [("T3GapWritten", false), ("T3GapAloud", true)] {
            let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), name, |n, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if n == 0 && sound(msg).is_some() => vec![(300, heard("Fyll i formuläret")), (340, call("a", waits(1)))],
                _ if n == 0 && words(msg).is_some() => vec![(300, call("a", waits(1)))],
                _ if answer(msg).is_some() => vec![(300, says("Okej, nu nästa sida.")), (900, json!("1011"))],
                _ => vec![],
            }).await;
            if aloud {
                listen(&glide, &log).await;
                say(&glide, "fyll i", 200).await;
            } else {
                write(&glide, "Fyll i formuläret");
            }
            when(&log, |_, msg| (msg == "hung up").then_some(())).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let goes_on = log.lock().unwrap().iter().any(|(_, n, msg)| *n == 1 && words(msg).is_some_and(|w| w.contains("Fyll i formuläret")));
            let said = bar(&ui);
            if !goes_on && !said.iter().any(|s| s.starts_with("UNFINISHED")) {
                wrong.push(format!("{name}: {:#?} {said:#?}", sent(&log)));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The same, and Google refuses the new connection a few seconds later, and all that come
    /// after it. The bar has said that the AI thinks, and can't go on saying so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_line_that_cant_be_mended_is_told() {
        let (glide, ui, _log) = glide_on(Desktop::default(), AppConfig::default(), "NotMended", |n, msg| match () {
            _ if msg.get("setup").is_some() && n > 0 => vec![(if n == 1 { 3500 } else { 50 }, json!("1011"))],
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(300, call("a", json!([{"action": "press", "text": "f5", "effect": "none"}])))],
            _ if answer(msg).is_some() => vec![(300, says("Okej, nu nästa sida.")), (900, json!("1011"))],
            _ => vec![],
        }).await;
        write(&glide, "Fyll i formuläret");
        let (began, mut said) = (Instant::now(), Vec::new());
        while began.elapsed() < PATIENCE && !said.iter().any(|s: &String| s.starts_with("UNFINISHED")) {
            said.extend(bar(&ui));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        said.extend(bar(&ui));
        assert!(said.last().is_some_and(|last| last == "Ready") && said.iter().any(|s| s.starts_with("UNFINISHED")), "{said:#?}");
    }

    /// Someone writes something while Glide listens, and then changes it aloud. The connection
    /// breaks in the middle of the new thing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_connection_goes_on_with_the_last_thing_someone_said() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "T3Last", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && words(msg) == Some("svara Anna och säg ja") => vec![(400, call("a", waits(20)))],
            _ if n == 0 && sound(msg).as_deref() == Some("johan") => vec![(1700, heard("Nej, svara Johan i stället"))],
            _ if n == 0 && answer(msg).is_some_and(|(id, _)| id == "a") => vec![(500, call("b", waits(1))), (900, json!("1011"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        write(&glide, "svara Anna och säg ja");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        say(&glide, "johan", 900).await;
        let (_, again) = when(&log, |n, msg| words(msg).filter(|_| n == 1).map(str::to_string)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(again.contains("“Nej, svara Johan i stället”"), "{again} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// “Klicka på 3”, a page number, said in the middle of something else.
    #[tokio::test(flavor = "multi_thread")]
    async fn click_3_is_given_to_the_ai_also_in_the_middle_of_a_task() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "T3Three", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("vänta") => vec![(300, heard("Vänta på listan")), (302, call("a", waits(20)))],
            _ if sound(msg).as_deref() == Some("tre") => vec![(700, heard("Klicka på 3"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "vänta", 200).await;
        tokio::time::sleep(Duration::from_millis(3000)).await;
        say(&glide, "tre", 600).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(told(&log).contains("is for you"), "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// “Klicka på 3” in writing. The AI has been told to leave such words alone unless Glide says
    /// that they are for it.
    #[tokio::test(flavor = "multi_thread")]
    async fn click_3_in_writing_is_also_said_to_be_for_the_ai() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "T3Written", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        write(&glide, "click 3");
        when(&log, |_, msg| words(msg).map(drop)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let setup = log.lock().unwrap().iter().find_map(|(_, _, msg)| msg.get("setup").map(Value::to_string)).unwrap();
        assert!(setup.contains("do nothing and say nothing, unless Glide tells you that it's for you"));
        assert!(sent(&log).iter().any(|s| s.contains("is for you")), "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// The question that comes up. Waits for it.
    async fn asked(ui: &std::sync::mpsc::Receiver<UiEvent>) -> ApprovalPrompt {
        let began = Instant::now();
        while began.elapsed() < PATIENCE {
            if let Some(question) = ui.try_iter().find_map(|event| if let UiEvent::ApprovalNeeded(question) = event { Some(question) } else { None }) {
                return question;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it never asked");
    }

    /// A guide with “Nästa” in the same place on every page, and nothing to fill in. The AI
    /// looks at each page, and points a little too far to the right.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_guide_is_gone_through_to_the_end() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        for (name, allow_all) in [("GuideAll", true), ("GuideCareful", false)] {
            let pc = Desktop::default();
            let page = Arc::new(std::sync::atomic::AtomicUsize::new(1));
            // “Nästa” is at (500, 900): pixel 1280, 1296.
            pc.world().finds = Some(Box::new(|words, at, _| match at {
                Some((x, y)) if words == "Nästa" && (x - 1280).abs() < 384 && (y - 1296).abs() < 192 => found(How::Name, words, (1280, 1296)),
                None if words == "Nästa" => found(How::Name, words, (1280, 1296)),
                _ => Answer::default(),
            }));
            let turns = page.clone();
            pc.world().leads_to = Some(Box::new(move |w, did| if did == "click 1280,1296" {
                let n = turns.fetch_add(1, Ordering::SeqCst) + 1;
                w.after(250, move |w| w.paint(0, [200, 200, 1800, 900], 20 + 30 * n as u8));
            }));
            let (shown, mut calls) = (page.clone(), 0);
            let (glide, ui, log) = glide_as_set(pc.clone(), AppConfig { allow_all, ..Default::default() }, name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_none() && answer(msg).is_none() => vec![],
                // It sees which page it is.
                _ if shown.load(Ordering::SeqCst) > 6 => vec![(500, says("Klart."))],
                _ => {
                    calls += 1;
                    vec![(900, call(&format!("c{calls}"), json!([{"action": "click", "target": "Nästa", "x": 550, "y": 900, "effect": "none"}])))]
                }
            }).await;
            write(&glide, "gå igenom guiden till slutet åt mig");
            let hung_up = || log.lock().unwrap().iter().any(|(_, _, msg)| msg == "hung up");
            until(|| page.load(Ordering::SeqCst) > 6 || hung_up()).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(page.load(Ordering::SeqCst), 7, "{name}: it stopped halfway: {:#?} {:#?}", sent(&log), bar(&ui));
        }
    }

    /// “Godkänn att skicka?” People seldom answer with a single word.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_yes_in_a_few_words_leaves_the_question_too() {
        for (i, (said, is_yes)) in [("Ja, skicka mejlet", true), ("Okej, gör så", true), ("Okej, stopp", false), ("Okej, strunta i det", false)].into_iter().enumerate() {
            let mut begun = false;
            let (glide, ui, log) = glide_as_set(Desktop::default(), quietly(false), &format!("FewWords{i}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                    let mut plays = someone_says("Skicka mejlet", 500);
                    plays.push((2300, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}]))));
                    plays.extend(someone_says(said, 3500));
                    plays
                }
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            let question = asked(&ui).await;
            tokio::time::sleep(Duration::from_millis(3500)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(question.reply.is_closed(), !is_yes, "whether the question is gone after “{said}”");
            assert_eq!(ui.try_iter().any(|event| matches!(event, UiEvent::SaidYes)), is_yes, "whether it says what to press after “{said}”");
        }
    }

    /// The AI writes a long letter, and the person goes to a chat meanwhile. There they cough, or
    /// hear a message. The letter still isn't for the chat.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_doesnt_send_the_letter_to_the_chat() {
        let pc = Desktop::default();
        let mut begun = false;
        let letter = "Hej Anna! Vi ses på fredag klockan tre, om det passar dig. ".repeat(3);
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "LetterCough", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Skriv ett brev till Anna", 500);
                plays.push((6000, call("a", json!([
                    {"action": "type", "text": letter, "effect": "none"},
                    {"action": "press", "text": "enter", "effect": "none"},
                ]))));
                plays
            }
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        tokio::time::sleep(Duration::from_millis(2300)).await;
        pc.world().person_presses();
        pc.world().bring_id(200);
        // A second later, only the microphone hears it.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        say(&glide, "host", 350).await;
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let world = pc.world();
        assert!(world.typed.is_empty() && world.did.is_empty(), "{:?}, {:?}: {result}", world.typed, world.did);
    }

    /// Someone plugs in a screen while Glide runs. The bar has to know, or it goes back to the
    /// old ones when it grows.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_hears_of_a_screen_that_is_plugged_in_later() {
        let pc = Desktop::default();
        pc.world().screens.truncate(1);
        let (glide, ui, _log) = glide_on(pc.clone(), quietly(true), "PlugIn", |_, _| vec![]).await;
        let hears = || ui.try_iter().filter_map(|event| if let UiEvent::MonitorsUpdated(screens, _) = event { Some(screens.len()) } else { None }).last();
        until(|| hears() == Some(1)).await;
        pc.world().screens = crate::made_up::SCREENS.to_vec();
        until(|| hears() == Some(2)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The same with a cough a little later, and an AI that takes its time.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_cough_leaves_the_ai_on_its_screen_too() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "LateCough", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![
                (1700, heard("Stäng fönstret på den andra skärmen")),
                (1710, call("a", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}]))),
            ],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                (300, says("Jag stänger det.")),
                (4300, call("b", json!([{"action": "click", "target": "Stäng", "x": 988, "y": 14, "effect": "none"}]))),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stäng", 900).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(2300)).await;
        glide.person.voice.begins(Instant::now());
        tokio::time::sleep(Duration::from_millis(500)).await;
        glide.person.voice.ends(Instant::now());
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 4457,110"], "{result} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// The AI has looked at the other screen and answered. The next request comes right after
    /// that, and is about the window they work in.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_right_after_an_answer_begins_at_the_window_in_use() {
        let mut begun = false;
        let (glide, _ui, log) = glide_on(Desktop::default(), quietly(true), "RightAfter", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Vad finns det på den andra skärmen?", 500);
                plays.push((2300, call("a", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}]))));
                plays
            }
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                (300, says("Det finns en chatt.")),
                (1300, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
                (2700, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
                (3480, heard("Skrolla ner i brevet")),
                (3500, call("b", json!([{"action": "scroll", "dy": 600, "effect": "none"}]))),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        let (_, result) = when(&log, answered("a")).await;
        assert!(result.contains("The picture shows screen 2 of 2"), "{result}");
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(result.contains("The picture shows screen 1 of 2"), "{result}");
    }

    /// Someone does one thing in the window in front, goes to the chat on the other screen and
    /// says what to click there. The call comes a hair before the words that led to it, and
    /// Google hasn't said that it hears anyone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_that_comes_before_its_words_is_about_the_screen_they_talked_about() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "BeforeWords", |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("tryck") => vec![(300, heard("Tryck på F5")), (340, call("a", json!([{"action": "press", "text": "f5", "effect": "none"}])))],
            Some("skicka") => vec![(1700, call("b", clicks_at("Skicka", 500))), (1740, heard("Klicka på Skicka"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "tryck", 200).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        pc.world().bring_id(200);
        pc.world().paint(1, [300, 300, 900, 400], 60);
        tokio::time::sleep(Duration::from_millis(1800)).await;
        say(&glide, "skicka", 700).await;
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // On screen 2.
        assert!(done_on(&pc).last().is_some_and(|did| did.starts_with("click 3520,")), "{:?}: {result}", done_on(&pc));
    }

    /// Notepad is opened early and comes up on the other screen. The AI clicks in it before it
    /// writes.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_clicks_in_what_was_opened_early() {
        use crate::made_up::Window;
        for comes_up in [300, 1300, 1700] {
            let pc = Desktop::default();
            let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 1, field: Some(("text", true)) };
            pc.world().apps.insert("notepad".into(), (Duration::from_millis(comes_up), notepad));
            pc.world().leads_to = Some(Box::new(move |w, did| if did == "open notepad" {
                w.after(comes_up, |w| w.paint(1, [100, 100, 1500, 800], 60));
            }));
            let writes = json!([{"action": "click", "target": "Textredigerare", "x": 500, "y": 500, "effect": "none"}, {"action": "type", "text": "hej", "effect": "none"}]);
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("EarlyClick{comes_up}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(2300, heard("Öppna anteckningar och skriv hej")), (3700, call("a", writes.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            until(|| glide_core::app_index::cached_app_count() > 0).await;
            glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
            say(&glide, "öppna", 1200).await;
            let (_, result) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let typed = pc.world().typed.get(&300).cloned();
            assert_eq!(typed.as_deref(), Some("hej"), "{comes_up}: {:?} {result} {:#?}", done_on(&pc), bar(&ui));
        }
    }

    /// Two calls at once: Word, and what to write in it. Word takes a while, and the person
    /// writes a built-in command instead.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_waits_for_an_app_isnt_written_after_a_command_of_theirs() {
        let pc = with_a_chat(4000, 1, |_| {});
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "WaitsForWord", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![
                (300, call("a", json!([{"action": "open", "text": "word", "effect": "none"}]))),
                (320, call("b", json!([{"action": "type", "text": "Hej Anna!", "effect": "none"}]))),
            ],
            _ => vec![],
        }).await;
        write(&glide, "öppna word och skriv hej till Anna");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        write(&glide, "ångra");
        let (_, result) = when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(pc.world().typed.is_empty(), "{:?} {:?}: {result} {:#?} {:#?}", pc.world().typed, done_on(&pc), sent(&log), bar(&ui));
    }

    /// Live models may repeat themselves more than once, also when they have heard that it was
    /// done. A message is still only sent once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_is_sent_once_by_an_ai_that_repeats_itself_twice() {
        let pc = Desktop::default();
        shows_clicks(&pc);
        let send = json!([
            {"action": "type", "text": "Jag kommer", "effect": "none"},
            {"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "none"},
        ]);
        let mut n = 0;
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Thrice", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if (words(msg).is_some() || answer(msg).is_some()) && n < 3 => {
                n += 1;
                vec![(600, call(&format!("c{n}"), send.clone()))]
            }
            _ => vec![],
        }).await;
        write(&glide, "say that I’m coming");
        let (_, third) = when(&log, answered("c3")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).iter().filter(|did| did.starts_with("click")).count(), 1, "{:?} {third}", done_on(&pc));
    }

    /// “Klicka på Nästa”, and when that is done “en gång till”, in writing. The AI ends its turn
    /// without a word, and does it when Glide gets it to go on.
    #[tokio::test(flavor = "multi_thread")]
    async fn once_more_is_done_also_when_the_ai_was_silent_at_first() {
        let pc = Desktop::default();
        shows_clicks(&pc);
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "OnceMore", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("klicka på Nästa") => vec![(300, call("c1", clicks_at("Nästa", 500)))],
            _ if words(msg) == Some("gör det en gång till") => vec![(300, turn_over())],
            // Glide asks it to go on.
            _ if words(msg).is_some() => vec![(300, call("c2", clicks_at("Nästa", 500)))],
            _ if answer(msg).is_some() => vec![(200, says("Klart."))],
            _ => vec![],
        }).await;
        write(&glide, "klicka på Nästa");
        when(&log, answered("c1")).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        write(&glide, "gör det en gång till");
        let (_, result) = when(&log, answered("c2")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 2, "{result} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// One thing is done, and then something else is asked for in the same conversation. The AI
    /// ends its turn without doing anything. If it doesn't hear that, it may well say that it's
    /// done.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_request_that_led_to_nothing_is_told_so() {
        let (glide, ui, log) = glide_on(Desktop::default(), AppConfig::default(), "Second", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("klicka på Nästa") => vec![(300, call("c1", clicks_at("Nästa", 500)))],
            _ if words(msg) == Some("fyll i mitt namn") => vec![(300, turn_over())],
            _ if answer(msg).is_some() => vec![(200, says("Klart."))],
            _ if words(msg).is_some() => vec![(200, says("Okej."))],
            _ => vec![],
        }).await;
        write(&glide, "klicka på Nästa");
        when(&log, answered("c1")).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        write(&glide, "fyll i mitt namn");
        tokio::time::sleep(Duration::from_millis(7500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(told(&log).contains("nothing has happened yet"), "{:#?} {:?}", sent(&log), bar(&ui).last());
    }

    /// All of the sound has come, and the last words in writing come just after that, as they
    /// often do. Google has said goodbye.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_last_words_after_a_whole_answer_ask_for_nothing_more() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "LastWords", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && sound(msg).is_some() => vec![
                (0, json!({"goAway": {"timeLeft": "50s"}})),
                (300, heard("Vad är klockan i Tokyo?")),
                (600, piece("Klockan i Tokyo är halv nio på kvällen, ")),
                (950, json!({"serverContent": {"generationComplete": true}})),
                (1000, piece("och det är lördag där.")),
                (7000, turn_over()),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "tid", 200).await;
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let again: Vec<String> = log.lock().unwrap().iter().filter(|(_, n, _)| *n == 1).filter_map(|(_, _, msg)| words(msg).map(str::to_string)).collect();
        assert!(again.is_empty(), "{again:?} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Google says goodbye in the middle of a long task. The AI has just said a few words, and
    /// asks for its next step two and a half seconds later.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_planned_new_connection_waits_for_the_ais_next_call() {
        for (name, aloud) in [("PlannedAloud", true), ("PlannedWritten", false)] {
            let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), name, |n, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if n == 0 && sound(msg).is_some() => vec![(300, heard("Fyll i formuläret")), (340, call("a", waits(1)))],
                _ if n == 0 && words(msg).is_some() => vec![(300, call("a", waits(1)))],
                _ if n == 0 && answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                    (0, json!({"goAway": {"timeLeft": "50s"}})),
                    (400, says("Okej, nu nästa sida.")),
                    (2900, call("b", waits(1))),
                ],
                _ => vec![],
            }).await;
            if aloud {
                listen(&glide, &log).await;
                say(&glide, "fyll i", 200).await;
            } else {
                write(&glide, "Fyll i formuläret");
            }
            when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_secs(6)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let all = log.lock().unwrap().clone();
            let done = all.iter().any(|(_, n, msg)| *n == 0 && answer(msg).is_some_and(|(id, _)| id == "b"));
            let goes_on = all.iter().any(|(_, n, msg)| *n == 1 && words(msg).is_some_and(|w| w.contains("Fyll i formuläret")));
            assert!(done || goes_on, "{name}: {:#?} {:?}", sent(&log), bar(&ui));
        }
    }

    /// The AI asks for the same click twice more before it has got the answer to the first
    /// one, with another reason or a place that is a hair away.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_click_asked_for_twice_is_done_once() {
        let click = |x: u32, reason: &str| json!([{"action": "click", "target": "Skicka", "x": x, "y": 500, "effect": "none", "reason": reason}]);
        let write_in = |reason: &str| json!([
            {"action": "click", "target": "Meddelande", "x": 400, "y": 700, "effect": "none", "reason": reason},
            {"action": "type", "text": "Jag kommer", "effect": "none"},
        ]);
        for (name, first, second) in [
            ("TwiceReason", click(500, "Send it"), click(500, "Sending the message")),
            ("TwicePlace", click(500, "Send it"), click(503, "Send it")),
            ("TwiceText", write_in("Write it"), write_in("Writing it")),
        ] {
            let pc = Desktop::default();
            pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("click") {
                let shade = 40 + (w.did.len() as u8) * 60;
                w.paint(0, [300, 300, 900, 300], shade);
            }));
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(0, call("a", first.clone())), (600, call("b", second.clone())), (650, call("c", second.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "say that I’m coming");
            let (_, result) = when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let clicks = done_on(&pc).iter().filter(|did| did.starts_with("click")).count();
            assert_eq!(clicks, 1, "{name}: {:?}, {:?}: {result}", done_on(&pc), pc.world().typed);
        }
    }

    /// Someone writes something new while the first call is being done. The second one was
    /// planned before that.
    #[tokio::test(flavor = "multi_thread")]
    async fn steps_that_wait_are_never_done_after_new_words() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Waits", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("answer Anna") => vec![(0, call("a", waits(5))), (100, call("b", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        write(&glide, "answer Anna");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        write(&glide, "no, don’t send it");
        let (_, result) = when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty() && result.contains("something new"), "{:?}: {result}", done_on(&pc));
    }

    /// The AI often says something short when it hears what came of its steps, and that turn
    /// ends before the next steps come in a turn of their own.
    #[tokio::test(flavor = "multi_thread")]
    async fn escape_ends_a_task_also_after_the_ai_has_said_something() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "Between", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(0, call("a", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(100, says("Okay, now the next page.")), (900, call("b", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(2500, call("c", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        write(&glide, "fill in the form");
        when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        pc.world().person_presses_escape();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty(), "Escape was pressed, and then it did {:?}. The bar said {:#?}", done_on(&pc), bar(&ui));
    }

    /// The same, and then the connection breaks.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_goes_on_in_a_new_connection_after_the_ai_has_said_something() {
        let (glide, _ui, log) = glide_with_a_stand_in("Silent", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && words(msg).is_some() => vec![(0, call("a", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(100, says("Okay, now the next page.")), (900, call("b", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(400, json!("1011"))],
            _ => vec![],
        }).await;
        write(&glide, "fill in the form");
        when(&log, answered("b")).await;
        when(&log, |n, msg| words(msg).filter(|w| n == 1 && w.contains("fill in the form")).map(drop)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The connection breaks before the AI has said anything about a click. The new one is
    /// told to go on, and asks for the same click once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_isnt_done_twice_in_a_new_connection() {
        let pc = Desktop::default();
        shows_clicks(&pc);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Twice", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && words(msg).is_some() => vec![(200, call("a", clicks_at("Skicka", 500)))],
            _ if n == 0 && answer(msg).is_some() => vec![(3600, json!("1011"))],
            _ if n == 1 && words(msg).is_some() => vec![(700, call("b", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        write(&glide, "send it");
        when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 1, "{:?} {:#?}", done_on(&pc), sent(&log));
    }

    /// Someone writes the next thing while the AI is still answering the one before.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_request_isnt_over_when_the_answer_before_it_is() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "Old", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("what is this") => vec![(400, piece("It is ")), (900, piece("a letter ")), (1200, piece("to "))],
            // This is what Google really does: new words end what the AI was saying.
            _ if words(msg).is_some() => vec![
                (0, json!({"serverContent": {"interrupted": true}})),
                (5, turn_over()),
                (2500, call("b", clicks_at("Skicka", 500))),
            ],
            _ => vec![],
        }).await;
        write(&glide, "what is this");
        let (asked, _) = when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep_until((asked + Duration::from_millis(1300)).into()).await;
        // Something has changed on the screen, so a picture goes with the new words.
        pc.world().paint(0, [300, 300, 900, 600], 40);
        write(&glide, "answer it and send");
        when(&log, |_, msg| words(msg).filter(|w| *w == "answer it and send").map(drop)).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        let said = bar(&ui);
        pc.world().person_presses_escape();
        tokio::time::sleep(Duration::from_millis(3000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty(), "Escape was pressed, and then it did {:?}. Before that the bar said {said:#?}", done_on(&pc));
    }

    /// The pause after 20 rounds tells the person to press Continue.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_pause_offers_continue_also_when_the_ai_has_said_something() {
        let mut calls = 0;
        let (glide, ui, log) = glide_with_a_stand_in("Pause", move |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && (words(msg).is_some() || answer(msg).is_some()) => {
                calls += 1;
                vec![(0, says("Next.")), (5, call(&format!("c{calls}"), json!([{"action": "press", "effect": "none"}])))]
            }
            _ => vec![],
        }).await;
        write(&glide, "answer Anna and say yes");
        when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let said = bar(&ui);
        assert!(said.iter().any(|s| s.starts_with("ERROR Paused")), "{said:#?}");
        assert!(said.iter().any(|s| s == "UNFINISHED answer Anna and say yes"), "there is nothing to press: {said:#?}");
    }

    /// A door slams while the AI thinks about the next step. The words that led to the first
    /// one come a little before it, or a little after.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_noise_doesnt_end_a_spoken_task() {
        for (name, words_at, call_at) in [("DoorBefore", 300, 340), ("DoorAfter", 340, 300)] {
            let (glide, _ui, log) = glide_on(Desktop::default(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).as_deref() == Some("fyll i") => vec![(words_at, heard("Fyll i formuläret")), (call_at, call("a", waits(1)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                    (200, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
                    (260, json!({"serverContent": {"interrupted": true}})),
                    (320, turn_over()),
                    (900, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
                ],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            when(&log, |_, msg| words(msg).filter(|w| w.contains("only a sound")).map(drop)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        }
    }

    /// Somebody comes into the room, and the microphone is turned off in the middle of a task. That
    /// goes on, Google gets no more sound, and what is written is said to the same AI.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_goes_on_when_the_microphone_is_turned_off() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "Mute", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", clicks_at("Namn", 100)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1200, call("b", clicks_at("Adress", 200)))],
            _ if words(msg) == Some("skicka det") => vec![(600, call("c", clicks_at("Skicka", 300)))],
            _ if answer(msg).is_some() => vec![(100, says("Klart."))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        until(|| ui.try_iter().any(|event| matches!(event, UiEvent::MicState(false)))).await;
        // What it heard just before that comes a moment later.
        glide.mic.send(MicEvent::LivePcm16(b"hej Johan".to_vec())).unwrap();
        when(&log, answered("b")).await;
        until(|| shown_answer(&ui).contains("Klart")).await;
        write(&glide, "skicka det");
        when(&log, answered("c")).await;
        // And back again, in the same conversation.
        listen(&glide, &log).await;
        say(&glide, "en gång till", 200).await;
        when(&log, |_, msg| sound(msg).filter(|heard| heard == "en gång till")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 3, "{:?} {:#?}", done_on(&pc), sent(&log));
        let log = log.lock().unwrap();
        assert!(log.iter().all(|(_, connection, _)| *connection == 0), "it's one conversation");
        let ends = |msg: &Value| msg["realtimeInput"]["audioStreamEnd"] == true;
        let sounds: Vec<String> = log.iter().filter_map(|(_, _, msg)| sound(msg).or(ends(msg).then(|| "(the end)".into()))).collect();
        assert_eq!(sounds, ["fyll i", "(the end)", "en gång till"]);
    }

    /// They say what to do and turn off the microphone at once. Google has the words a second later.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_last_thing_said_before_the_microphone_is_turned_off_is_done() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "MuteAtOnce", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if msg["realtimeInput"]["audioStreamEnd"] == true => vec![(400, heard("Klicka på Spara")), (900, call("a", clicks_at("Spara", 100)))],
            _ if answer(msg).is_some() => vec![(100, says("Klart."))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "klicka", 300).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        let mut told = Vec::new();
        until_told(&ui, &mut told, |event| matches!(event, UiEvent::ReplyDelta(text) if text.contains("Klart"))).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        told.extend(ui.try_iter());
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 1, "{:?}", done_on(&pc));
        let off = told.iter().position(|event| matches!(event, UiEvent::MicState(false))).unwrap();
        let waves: Vec<WaveMode> = told[off..].iter().filter_map(|event| if let UiEvent::Status { wave, .. } = event { Some(*wave) } else { None }).collect();
        assert!(!waves.contains(&WaveMode::Listening) && waves.last() == Some(&WaveMode::Idle), "nobody listens any more: {waves:?}");
    }

    /// Everything that the window hears until something comes.
    async fn until_told(ui: &std::sync::mpsc::Receiver<UiEvent>, told: &mut Vec<UiEvent>, is_it: impl Fn(&UiEvent) -> bool) {
        let began = Instant::now();
        while !told.iter().any(&is_it) {
            assert!(began.elapsed() < PATIENCE, "it never came");
            told.extend(ui.try_iter());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The microphone begins to hear someone, and stops, so many milliseconds after `since`.
    async fn the_microphone_hears(glide: &RuntimeHandle, since: Instant, them: &[(u64, u64)]) {
        for (began, ended) in them {
            tokio::time::sleep_until((since + Duration::from_millis(*began)).into()).await;
            glide.person.voice.begins(Instant::now());
            tokio::time::sleep_until((since + Duration::from_millis(*ended)).into()).await;
            glide.person.voice.ends(Instant::now());
        }
    }

    /// “Nej, vänta … klicka på Avbryt i stället” takes three seconds to say. In the middle of that,
    /// the AI gets to know what came of a step, and asks for the next one. The microphone may
    /// not hear someone who talks quietly, and takes the pause for the end.
    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_clicked_in_the_middle_of_a_long_sentence() {
        for (name, them) in [("LongSentence", &[][..]), ("LongSentence2", &[(0, 600), (900, 3200)])] {
            let pc = Desktop::default();
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).as_deref() == Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", clicks_at("Namn", 100)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                    (0, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
                    (2100, call("b", clicks_at("Adress", 200))),
                    (3600, heard("Nej, vänta, klicka på Avbryt i stället")),
                    (3600, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
                    (3900, call("c", clicks_at("Avbryt", 300))),
                ],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            let (began, _) = when(&log, answered("a")).await;
            the_microphone_hears(&glide, began, them).await;
            when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), 2, "{name}: {:?}", done_on(&pc));
            let (_, b) = when(&log, answered("b")).await;
            assert!(b.contains("something new"), "{b}");
        }
    }

    /// Someone coughs while a step is done, and still does when Google gets to know what came of
    /// it. Whatever the AI was to say about that is gone. For the microphone it's over sooner.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_that_outlasts_the_steps_doesnt_end_the_task() {
        let (glide, _ui, log) = glide_on(Desktop::default(), quietly(true), "Outlasts", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("fyll i") => vec![
                (300, heard("Fyll i formuläret")),
                (340, call("a", waits(1))),
                (800, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
                (860, json!({"serverContent": {"interrupted": true}})),
                (920, turn_over()),
                (2100, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        let (began, _) = when(&log, |_, msg| sound(msg)).await;
        the_microphone_hears(&glide, began, &[(500, 1200)]).await;
        let (ended, _) = when(&log, answered("a")).await;
        let (asked, ()) = when(&log, |_, msg| words(msg).filter(|w| w.contains("only a sound")).map(drop)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(asked - ended < Duration::from_secs(12), "{:?}", asked - ended);
    }

    /// “Visa nästa bild”. An AI that goes back up on the page and tries once more surely means what
    /// it points at, and not the link with that name at the end of the page.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_scrolls_only_once_to_the_same_words() {
        use crate::made_up::{another_row, found, World};
        use crate::servers::{Answer, How};
        let there = |w: &mut World| {
            w.further_down.insert("Nästa".into(), Box::new(|w| w.paint(0, [0, 0, 2560, 1400], 40)));
        };
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, at, exact| at.map_or_else(Answer::default, |at| match exact {
            true => found(How::Other, "Bild 2", at),
            false => another_row("Bild 2", at),
        })));
        there(&mut pc.world());
        pc.world().leads_to = Some(Box::new(move |w, did| if did.starts_with("scroll -") {
            w.paint(0, [0, 0, 2560, 1400], 235);
            there(w);
        }));
        let mut n = 0;
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "OnlyOnce", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(300, call("c0", clicks_at("Nästa", 300)))],
            _ => match answer(msg) {
                Some((_, result)) if n < 4 => {
                    n += 1;
                    let up = json!([{"action": "scroll", "dy": -3000, "effect": "none"}]);
                    let next = match () {
                        _ if result.contains("Glide has scrolled to it") => up,
                        _ if result.contains("enlarged part") => clicks_at("Nästa", 500),
                        _ => clicks_at("Nästa", 300),
                    };
                    vec![(500, call(&format!("c{n}"), next))]
                }
                _ => vec![],
            },
        }).await;
        write(&glide, "visa nästa bild");
        when(&log, answered("c4")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let did = done_on(&pc);
        assert!(did.len() == 4 && did[0] == "show Nästa" && did[1].starts_with("scroll -") && did[2].starts_with("click"), "{did:?}");
        assert_eq!(did[3], "show Nästa", "it has got on since then, so this is about something new");
    }

    /// The AI's turn ends without a word, although someone wrote something.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_written_while_glide_listens_isnt_dropped() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "Dropped", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("answer Anna") => vec![(300, turn_over())],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        write(&glide, "answer Anna");
        tokio::time::sleep(Duration::from_millis(7000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(told(&log).contains("nothing has happened yet"), "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Google goes silent for good. It's asked once more, and then Glide goes on listening.
    /// What someone has written, they can try again.
    #[ignore = "it takes a minute"]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_silent_google_is_given_up_also_while_glide_listens() {
        let runs = [("GoneAloud", true), ("GoneWritten", false)].map(|(name, aloud)| tokio::spawn(async move {
            let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), name, |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(300, heard("Fyll i formuläret")), (340, call("a", waits(1)))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            if aloud {
                say(&glide, "fyll i", 200).await;
            } else {
                write(&glide, "Fyll i formuläret");
            }
            tokio::time::sleep(Duration::from_secs(58)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let (said, sent) = (bar(&ui), sent(&log));
            let asked = sent.iter().filter(|s| s.contains(" words ")).count();
            assert_eq!(asked, if aloud { 1 } else { 2 }, "{name}: {sent:#?}");
            assert_eq!(said.iter().any(|s| s == "UNFINISHED Fyll i formuläret"), !aloud, "{name}: {said:#?}");
            assert!(said.iter().rev().any(|s| s == listening()) && !sent.iter().any(|s| s.contains("hung up")), "{name}: {sent:#?}");
        }));
        for run in runs {
            run.await.unwrap();
        }
    }

    /// Someone in the room says something while the AI talks, and they turn off the microphone. Google
    /// never says that the turn is over.
    #[ignore = "it takes half a minute"]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_doesnt_think_for_ever_when_the_microphone_is_off() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "MuteForEver", |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("klockan") => vec![(300, heard("Vad är klockan?")), (500, piece("Den är "))],
            Some("middag") => vec![(300, json!({"serverContent": {"interrupted": true}}))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "klockan", 200).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        say(&glide, "middag", 900).await;
        let mut told: Vec<UiEvent> = ui.try_iter().collect();
        mutes(&glide);
        for (after, right) in [(5, crate::BarMode::Busy), (18, crate::BarMode::Idle)] {
            tokio::time::sleep(Duration::from_secs(after)).await;
            told.extend(ui.try_iter());
            assert_eq!(bar_is(&told), right, "{after}");
        }
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Google sends an answer faster than it's heard, and says that the turn is over when it
    /// would have been heard to the end.
    #[ignore = "it takes half a minute"]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_long_answer_isnt_disturbed() {
        let (glide, _ui, log) = glide_on(Desktop::default(), quietly(true), "Long", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(300, heard("Läs upp mejlet")), (340, call("a", waits(1)))],
            _ if answer(msg).is_some() => vec![
                (300, piece("The mail says that ")),
                (900, piece("the meeting is on Friday, and a lot more.")),
                (1000, json!({"serverContent": {"generationComplete": true}})),
                (33_000, turn_over()),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "läs upp", 200).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_secs(31)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!sent(&log).iter().any(|s| s.contains(" words ")), "{:#?}", sent(&log));
    }

    /// A click that can be seen, so that it matters whether it's done once more.
    fn shows_clicks(pc: &Desktop) {
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("click") {
            let shade = 40 + (w.did.len() as u8) * 50;
            w.paint(0, [300, 300, 900, 300], shade);
        }));
    }

    /// The AI does what someone says, and ends its turn without a word. It has nothing to add,
    /// and one that is told to go on may do it all once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spoken_task_that_ends_without_a_word_isnt_done_twice() {
        let pc = Desktop::default();
        shows_clicks(&pc);
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "QuietEnd", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(300, heard("Klicka på Skicka")), (340, call("a", clicks_at("Skicka", 500)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(300, turn_over())],
            _ if words(msg).is_some() => vec![(400, call("b", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "klicka", 200).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 1, "{:?} {:#?}", done_on(&pc), sent(&log));
    }

    /// The AI asks for the same click once more right after it has said that it's done. Glide
    /// refuses that, and the AI has nothing to add.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_repeat_after_the_end_is_never_done() {
        let pc = Desktop::default();
        shows_clicks(&pc);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Repeat", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("send it") => vec![(200, call("a", clicks_at("Skicka", 500)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(200, says("Sent.")), (900, call("b", clicks_at("Skicka", 500)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(200, turn_over())],
            // It does as it's told.
            _ if words(msg).is_some() => vec![(400, call("c", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        write(&glide, "send it");
        when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 1, "{:?} {:#?}", done_on(&pc), sent(&log));
        // It was done with all of it, so nobody asks it to go on.
        assert_eq!(sent(&log).iter().filter(|s| s.contains(" words ")).count(), 1, "{:#?}", sent(&log));
    }

    /// Someone says something about the window they are in now, and then coughs before the AI
    /// has asked for its steps.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_doesnt_make_an_old_picture_count() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "OldPicture", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("tryck") => vec![(300, heard("Tryck på F5")), (340, call("a", json!([{"action": "press", "text": "f5", "effect": "none"}])))],
            _ if sound(msg).as_deref() == Some("skicka") => vec![(1700, heard("Klicka på Skicka")), (2000, call("b", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "tryck", 200).await;
        when(&log, answered("a")).await;
        // They go on in the chat on the other screen.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        pc.world().bring_id(200);
        pc.world().paint(1, [300, 300, 900, 400], 60);
        tokio::time::sleep(Duration::from_millis(1800)).await;
        say(&glide, "skicka", 700).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        glide.person.voice.begins(Instant::now());
        tokio::time::sleep(Duration::from_millis(300)).await;
        glide.person.voice.ends(Instant::now());
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // On screen 2.
        assert!(done_on(&pc).last().is_some_and(|did| did.starts_with("click 3520,")), "{:?}: {result} {:#?}", done_on(&pc), sent(&log));
    }

    /// Someone talks to Glide, and then writes that it shouldn't after all.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_asked_for_aloud_isnt_done_after_written_words() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "Aloud", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(300, heard("Svara och skicka")), (302, call("a", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1200, call("b", clicks_at("Skicka", 500)))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "svara och skicka", 200).await;
        let (after, _) = when(&log, answered("a")).await;
        tokio::time::sleep_until((after + Duration::from_millis(1000)).into()).await;
        pc.world().paint(0, [300, 300, 900, 600], 40);
        write(&glide, "no, don't send it");
        tokio::time::sleep(Duration::from_millis(3000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty(), "it did {:?}. {:#?} {:#?}", done_on(&pc), sent(&log), bar(&ui));
    }

    /// “Klicka på 3” is about a page or a key on the calculator when Glide shows no numbers of
    /// its own.
    #[test]
    fn click_3_is_for_the_ai_when_there_are_no_numbers() {
        let cfg = AppConfig { language: crate::config::Language::Sv, ..Default::default() };
        for words in ["klicka på 3", "Klicka på två", "click 5"] {
            assert!(!needs_no_ai(words, Numbers::None, &cfg, true), "{words}");
            assert!(needs_no_ai(words, Numbers::Shown, &cfg, true), "{words}");
            // Someone who has just seen them means one of them, and not a date with that number.
            assert!(needs_no_ai(words, Numbers::JustGone, &cfg, true), "{words}");
            assert!(needs_no_ai(words, Numbers::None, &cfg, false), "without an AI, Glide says how to get numbers: {words}");
        }
        assert!(!needs_no_ai("klicka på Skicka", Numbers::JustGone, &cfg, true));
        let gone = |secs: u64| NumberOverlayState { shown: Instant::now().checked_sub(Duration::from_secs(secs)), ..Default::default() }.now();
        assert_eq!((gone(21), gone(50), NumberOverlayState::default().now()), (Numbers::JustGone, Numbers::None, Numbers::None));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn click_3_said_aloud_is_given_to_the_ai_when_there_are_no_numbers() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "Three", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(300, heard("Click 3")), (400, turn_over())],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "click 3", 200).await;
        when(&log, |_, msg| words(msg).filter(|w| w.contains("“Click 3” is for you")).map(drop)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!bar(&ui).iter().any(|s| s.starts_with("ERROR")));
    }

    /// Google may send the words of one sentence in pieces. “Stoppa” is a stop, and “Stoppa
    /// musiken” is a request.
    #[tokio::test(flavor = "multi_thread")]
    async fn words_that_come_in_pieces_are_one_sentence() {
        for (name, pieces, stops) in [
            ("PiecesWhole", vec!["Stoppa musiken"], false),
            ("PiecesTwo", vec!["Stoppa", " musiken"], false),
            ("PiecesStop", vec!["Stoppa"], true),
            ("PiecesStops", vec!["Nej, ", "stoppa", "!"], true),
            // Two things that are put into words right after each other.
            ("PiecesAfter", vec!["Skriv till Anna", "Stopp"], true),
            ("PiecesBefore", vec!["Stopp.", "Öppna Word"], true),
        ] {
            let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => pieces.iter().enumerate().map(|(i, piece)| (300 + i as u64 * 60, heard(piece))).collect(),
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "stoppa", 200).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let said = bar(&ui);
            assert_eq!(said.iter().any(|s| s.starts_with("Stopped.")), stops, "{name}: {:?} {said:?}", sent(&log));
        }
        // What the AI is reminded of, when the connection is renewed in the middle of it.
        let (glide, _ui, log) = glide_on(Desktop::default(), quietly(true), "PiecesLong", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && sound(msg).is_some() => vec![
                (300, heard("Öppna den senaste")),
                (360, heard(" fakturan från Telia")),
                (420, heard(" och betala den.")),
                (700, json!("1011")),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "faktura", 200).await;
        let (_, again) = when(&log, |n, msg| words(msg).filter(|_| n == 1).map(str::to_string)).await;
        assert!(again.contains("“Öppna den senaste fakturan från Telia och betala den.”"), "{again}");
        // It's also for Glide itself, when it is as a whole.
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "PiecesOwn", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(300, heard("List")), (360, heard(" workflows"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "lista", 200).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let said = bar(&ui);
        assert!(said.iter().any(|s| s.starts_with("REPLY") && s.contains("workflows")), "{said:#?}");
    }

    /// Nothing more is done from the moment that someone says stop, although it takes a
    /// moment to know that there isn't more to come.
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_ends_the_steps_before_the_sentence_is_over() {
        let press = |keys: &str, times: usize| Value::from(vec![json!({"action": "press", "text": keys, "effect": "none"}); times]);
        let (many, one) = (press("tab", 8), press("f5", 1));
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "StopNow", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            // The words come just after the call, as those that led to it do. The next call
            // comes before it's known that this is all of the sentence.
            _ if sound(msg).is_some() => vec![(300, call("a", many.clone())), (1100, heard("Stopp")), (1140, call("b", one.clone()))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stopp", 200).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let then = done_on(&pc);
        when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!then.is_empty() && done_on(&pc) == then, "{then:?}, and after that {:?}", done_on(&pc));
    }

    /// Presses of a key, for the made-up AI to ask for.
    fn presses(keys: &str) -> Value {
        json!([{"action": "press", "text": keys, "effect": "none"}])
    }

    /// Something that takes long, with a key before and after it.
    fn a_long_job() -> Value {
        json!([
            {"action": "press", "text": "tab", "effect": "none"},
            {"action": "wait", "target": "Nothing has this name 4711", "seconds": 20, "effect": "none"},
            {"action": "press", "text": "f6", "effect": "none"},
        ])
    }

    /// Whether the microphone has been turned off, or the conversation has ended.
    fn has_ended(ui: &[UiEvent], log: &Log) -> bool {
        ui.iter().any(|event| matches!(event, UiEvent::MicState(false))) || log.lock().unwrap().iter().any(|(_, _, msg)| msg == "hung up")
    }

    /// “Stopp!” ends what is being done, and Glide goes on listening. An AI that goes on with the same
    /// thing all the same gets nothing done, and what they say next is.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spoken_stop_only_ends_the_job() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopJob", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
            Some("stopp") => vec![(900, heard("Stopp!"))],
            Some("i stället") => vec![(900, heard("Ladda om sidan i stället")), (1000, call("c", presses("f5")))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(400, call("b", presses("f6")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        // Something has come up because of the steps, and the AI would get to see it.
        pc.world().paint(0, [300, 300, 900, 600], 40);
        say(&glide, "stopp", 300).await;
        let (_, first) = when(&log, answered("a")).await;
        assert!(first.contains("said stop"), "{first}");
        let (_, second) = when(&log, answered("b")).await;
        assert!(second.contains("Nothing was done") && second.contains("said stop"), "{second}");
        assert_eq!(done_on(&pc), ["press tab in 100"]);
        let pictures = |log: &Log| log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
        assert_eq!(pictures(&log), 1, "none of what they didn't want leaves the PC: {:#?}", sent(&log));
        say(&glide, "i stället", 300).await;
        when(&log, answered("c")).await;
        assert_eq!(done_on(&pc), ["press tab in 100", "press f5 in 100"], "{:#?}", sent(&log));
        // It has to see what the screen looks like now, before it does what they want instead.
        assert_eq!(pictures(&log), 2, "{:#?}", sent(&log));
        let told: Vec<UiEvent> = ui.try_iter().collect();
        assert!(!has_ended(&told, &log), "{:#?}", sent(&log));
        let bar: Vec<&str> = told.iter().filter_map(|e| if let UiEvent::Status { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert!(bar.contains(&"Stopped. Still listening…"), "{bar:?}");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The red square and Escape end the microphone and the conversation, too.
    #[tokio::test(flavor = "multi_thread")]
    async fn escape_and_the_red_square_end_everything() {
        for (name, by_key) in [("AllKey", true), ("AllSquare", false)] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", waits(20)))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            match by_key {
                true => pc.world().person_presses_escape(),
                false => glide.cmd_tx.send(AppCommand::StopAll).unwrap(),
            }
            when(&log, |_, msg| (msg == "hung up").then_some(())).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(told.iter().any(|event| matches!(event, UiEvent::MicState(false))), "{name}");
        }
    }

    /// Someone coughs after “stopp”, and the AI takes up what it was doing. Nobody has asked for that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_after_a_stop_starts_nothing() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        for tells in [false, true] {
            let pc = Desktop::default();
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopCough{tells}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                Some("stopp") => vec![(700, heard("Stopp"))],
                Some("host") if tells => vec![(100, voice(true)), (400, voice(false)), (900, call("b", presses("f5")))],
                Some("host") => vec![(900, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            say(&glide, "stopp", 300).await;
            tokio::time::sleep(Duration::from_millis(2500)).await;
            say(&glide, "host", 300).await;
            let (_, answer) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(answer.contains("said stop"), "{tells}: {answer}");
            assert_eq!(done_on(&pc), ["press tab in 100"], "{tells}: {:#?}", sent(&log));
        }
    }

    /// The AI may ask for a step before Google has sent the words that led to it.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_they_want_after_a_stop_may_come_before_its_words() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "StopThen", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(700, heard("Stopp"))],
            Some("ladda om") => vec![(900, call("a", presses("f5"))), (1400, heard("Ladda om sidan"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        say(&glide, "ladda om", 300).await;
        when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press f5 in 100"], "{:#?}", sent(&log));
    }

    /// An AI that goes on for ever after “stopp” costs money and never lets go. Then all of it ends.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ai_that_never_stops_is_hung_up_on() {
        let pc = Desktop::default();
        let mut n = 0;
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopNever", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
            Some("stopp") => vec![(700, heard("Stopp"))],
            _ if answer(msg).is_some_and(|(_, what)| what.contains("said stop")) => {
                n += 1;
                // Google has never answered faster than in half a second.
                vec![(600, call(&format!("b{n}"), presses("f5")))]
            }
            _ if answer(msg).is_some() => vec![(1500, call("b0", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        say(&glide, "stopp", 300).await;
        when(&log, |_, msg| (msg == "hung up").then_some(())).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press tab in 100"], "{:#?}", sent(&log));
        assert_eq!(bar(&ui).last().map(String::as_str), Some("Stopped."));
    }

    /// A full stop that comes late, and a sound that Google only calls that, are nothing new. “Sluta
    /// lyssna” is about the microphone, too.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_words_end_a_stop_and_only_some_end_everything() {
        for (name, aloud, after, ends) in [("StopDot", "Stopp", "!", false), ("StopNoise", "Stopp", "<noise>", false), ("StopHear", "Sluta lyssna.", "", true)] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                Some("stopp") => vec![(700, heard(aloud)), (1500, heard(after)), (1800, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            say(&glide, "stopp", 300).await;
            match ends {
                true => drop(when(&log, |_, msg| (msg == "hung up").then_some(())).await),
                false => drop(when(&log, answered("b")).await),
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["press tab in 100"], "{name}: {:#?}", sent(&log));
            assert_eq!(has_ended(&told, &log), ends, "{name}: {:#?}", sent(&log));
        }
    }

    /// Someone who talks may just as well write “stopp”.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_written_stop_is_the_same_while_glide_listens() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopWrite", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
            Some("ladda om") => vec![(900, heard("Ladda om sidan")), (1000, call("c", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        write(&glide, "stopp");
        let (_, first) = when(&log, answered("a")).await;
        assert!(first.contains("said stop"), "{first}");
        say(&glide, "ladda om", 300).await;
        when(&log, answered("c")).await;
        let told: Vec<UiEvent> = ui.try_iter().collect();
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press tab in 100", "press f5 in 100"], "{:#?}", sent(&log));
        assert!(!has_ended(&told, &log), "{:#?}", sent(&log));
    }

    /// The line breaks just after “stopp”. The new one isn't told to go on with what they stopped.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_stopped_isnt_taken_up_in_a_new_connection() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopLine", move |n, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
            Some("stopp") => vec![(900, heard("Stopp!"))],
            _ if n == 0 && answer(msg).is_some() => vec![(100, json!("1011"))],
            Some("ladda om") => vec![(900, heard("Ladda om sidan")), (1000, call("c", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        say(&glide, "stopp", 300).await;
        let (_, setup) = when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then(|| msg.to_string())).await;
        assert!(!setup.contains("Stopp!"), "untrusted memory must not be in systemInstruction");
        let (_, history_msg) = when(&log, |n, msg| (n == 1 && parts(msg).any(|p| p["text"].as_str().is_some_and(|t| t.contains("Earlier conversation context")))).then(|| msg.to_string())).await;
        assert!(history_msg.contains("The user: Stopp!"), "{history_msg:.300}");
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let words = |log: &Log| log.lock().unwrap().iter().filter(|(_, n, msg)| *n == 1 && words(msg).is_some()).count();
        assert_eq!(words(&log), 0, "{:#?}", sent(&log));
        assert_eq!(bar(&ui).last().map(String::as_str), Some("Stopped. Still listening…"));
        say(&glide, "ladda om", 300).await;
        when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press tab in 100", "press f5 in 100"], "{:#?}", sent(&log));
    }

    /// “Avbryt” is a no to a question, and ends what it was about.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_takes_the_question_away_and_glide_goes_on_listening() {
        for (name, aloud) in [("StopAsk1", "Avbryt"), ("StopAsk2", "Stopp")] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("skicka") => vec![(300, heard("Skicka mejlet")), (340, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}])))],
                Some("nej") => vec![(700, heard(aloud))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(300, call("b", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}])))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "skicka", 200).await;
            let question = asked(&ui).await;
            say(&glide, "nej", 300).await;
            when(&log, answered("a")).await;
            when(&log, answered("b")).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(question.reply.is_closed(), "{name}: it is still up");
            assert!(done_on(&pc).is_empty() && !has_ended(&told, &log), "{name}: {:#?}", sent(&log));
            assert!(!told.iter().any(|event| matches!(event, UiEvent::ApprovalNeeded(_))), "{name}: it asks once more");
        }
    }

    /// The last thing that the bar says.
    fn last_in_the_bar(told: &[UiEvent]) -> String {
        told.iter().filter_map(|e| if let UiEvent::Status { text, .. } = e { Some(text.clone()) } else { None }).next_back().unwrap_or_default()
    }

    fn pictures_in(log: &Log) -> usize {
        log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count()
    }

    /// They say what to do, regret it at once and write “stopp”. Google has the words for what they
    /// said a moment after that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_written_stop_ends_what_was_said_just_before_it() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopWriteSaid", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("ladda om") => vec![(1000, heard("Ladda om sidan")), (1300, call("a", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "ladda om", 300).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        write(&glide, "stopp");
        let (_, a) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty(), "{:?} {a} {:#?} {:#?}", done_on(&pc), sent(&log), bar(&ui));
    }

    /// The microphone is turned off and on again just after “stopp”, and nobody has said anything more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_holds_when_the_microphone_is_turned_off_and_on() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopOnOff", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
            Some("stopp") => vec![(700, heard("Stopp")), (3000, call("b", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(1300)).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        let (_, b) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press tab in 100"], "{b} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// An app is opened early, and they say stop. It has drawn half of its window by then.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_picture_of_what_was_opened_early_leaves_after_a_stop() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(9000), notepad));
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopEarly", |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(900, heard("Stopp!"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
        say(&glide, "öppna", 500).await;
        until(|| !done_on(&pc).is_empty()).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        pc.world().paint(0, [100, 100, 1500, 800], 60);
        tokio::time::sleep(Duration::from_millis(2300)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pictures_in(&log), 1, "{:?} {:#?} {:#?}", done_on(&pc), sent(&log), bar(&ui));
    }

    /// The AI had asked for three things at once before it could know that they said stop.
    #[tokio::test(flavor = "multi_thread")]
    async fn calls_that_come_together_after_a_stop_count_as_one() {
        let pc = Desktop::default();
        let together = json!({"toolCall": {"functionCalls": (0..3).map(|n| json!({"id": format!("b{n}"), "name": "desktop", "args": {"steps": presses(["f5", "f6", "f7"][n])}})).collect::<Vec<_>>()}});
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopThree", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
            Some("stopp") => vec![(700, heard("Stopp")), (1500, together.clone())],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(3000)).await;
        let told: Vec<UiEvent> = ui.try_iter().collect();
        let ended = has_ended(&told, &log);
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press tab in 100"]);
        assert!(!ended, "{:#?} {:?}", sent(&log), last_in_the_bar(&told));
    }

    /// “Stopp”, and then “öppna anteckningar och skriv hej”. The app is opened early, and the AI
    /// has to see it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_sees_the_next_app_after_a_stop() {
        use crate::made_up::Window;
        for stops in [false, true] {
            let pc = Desktop::default();
            let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
            pc.world().apps.insert("notepad".into(), (Duration::from_millis(1500), notepad));
            pc.world().leads_to = Some(Box::new(|w, did| match did {
                "open notepad" => w.after(1500, |w| w.paint(0, [100, 100, 1500, 800], 60)),
                _ => w.paint(0, [200, 0, 300, 40], 90),
            }));
            let writes = json!([{"action": "press", "text": "ctrl+n", "effect": "none"}, {"action": "type", "text": "hej", "effect": "none"}]);
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopNext{stops}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("stopp") => vec![(700, heard("Stopp"))],
                Some("öppna") => vec![(3400, heard("Öppna anteckningar och skriv hej")), (4000, call("a", writes.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            until(|| glide_core::app_index::cached_app_count() > 0).await;
            if stops {
                say(&glide, "stopp", 300).await;
                tokio::time::sleep(Duration::from_millis(2500)).await;
            }
            // Something has changed since the last picture, so one goes when they begin to talk.
            pc.world().paint(0, [2000, 1000, 400, 300], 120);
            glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
            say(&glide, "öppna", 1200).await;
            let (_, result) = when(&log, answered("a")).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let texts: Vec<&str> = told.iter().filter_map(|e| if let UiEvent::Status { text, .. } = e { Some(text.as_str()) } else { None }).collect();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let typed = pc.world().typed.clone();
            assert_eq!(typed.get(&300).map(String::as_str), Some("hej"), "{stops}: {result} {typed:?} {:#?} {texts:#?}", sent(&log));
        }
    }

    /// “Sluta lyssna” comes in two pieces, half a second apart.
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_listening_may_come_in_two_pieces() {
        for ms in [200, 450, 550] {
            let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), &format!("StopHear{ms}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("sluta") => vec![(700, heard("Sluta")), (700 + ms, heard(" lyssna"))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "sluta", 500).await;
            tokio::time::sleep(Duration::from_millis(3000)).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let ended = has_ended(&told, &log);
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(ended, "{ms}: {:#?} {:?}", sent(&log), last_in_the_bar(&told));
        }
    }

    /// “Stopp nu!” comes in two pieces, half a second apart.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_isnt_undone_by_its_own_last_word() {
        for (n, last) in [" nu!", " tack.", " stopp", " Glide"].into_iter().enumerate() {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopNow{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                Some("stopp") => vec![(700, heard("Stopp")), (1150, heard(last)), (2000, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            say(&glide, "stopp", 400).await;
            let (_, b) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["press tab in 100"], "{last}: {b} {:#?} {:#?}", sent(&log), bar(&ui));
        }
    }

    /// The line breaks right after the word, before it's known that nothing comes after it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_just_before_the_line_breaks_counts() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopLineBreaks", move |n, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
            Some("stopp") if n == 0 => vec![(900, heard("Stopp!")), (1000, json!("1011"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        pc.world().paint(0, [300, 300, 900, 600], 40);
        say(&glide, "stopp", 300).await;
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let told = log.lock().unwrap().iter().filter(|(_, n, msg)| *n == 1 && (words(msg).is_some() || is_a_picture(msg))).count();
        assert_eq!(told, 0, "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Music plays, or a dog barks, after “stopp”. A call that comes then has to get an answer.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_after_a_stop_gets_an_answer_over_music_too() {
        for dog in [true, false] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopMusic{dog}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                Some("stopp") => vec![(700, heard("Stopp"))],
                Some("music") => vec![(1500, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            say(&glide, "stopp", 300).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let began = Instant::now();
            glide.person.voice.begins(began);
            glide.mic.send(MicEvent::LivePcm16("music".as_bytes().to_vec())).unwrap();
            let is_answered = || log.lock().unwrap().iter().any(|(_, _, msg)| answer(msg).is_some_and(|(id, _)| id == "b"));
            while began.elapsed() < Duration::from_secs(14) && !is_answered() {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if dog {
                    glide.person.voice.ends(Instant::now());
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    glide.person.voice.begins(Instant::now());
                }
            }
            let took = began.elapsed();
            let ok = is_answered();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(ok, "dog {dog}: no answer after {took:?} {:#?} {:#?}", sent(&log), bar(&ui));
        }
    }

    /// The AI reads something aloud, and they write “stopp”.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_written_stop_makes_the_ai_silent() {
        use base64::Engine;
        let loud: Vec<u8> = (0..2400).flat_map(|i| (((i as f32 * 0.25).sin() * 10000.0) as i16).to_le_bytes()).collect();
        let talks = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": base64::engine::general_purpose::STANDARD.encode(loud)}}]}, "outputTranscription": {"text": "bla "}}});
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "StopTalks", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("berätta") => std::iter::once((300, heard("Berätta en lång saga"))).chain((5..40).map(|n| (n * 100, talks.clone()))).collect(),
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "berätta", 200).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        write(&glide, "stopp");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = ui.try_iter().count();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let told: Vec<UiEvent> = ui.try_iter().collect();
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let speaks = told.iter().filter(|e| matches!(e, UiEvent::Status { wave: WaveMode::Speaking, .. } | UiEvent::ReplyDelta(_))).count();
        assert_eq!(speaks, 0, "{before} before that, and the bar says {:?}", last_in_the_bar(&told));
    }

    /// They say what to do and write “stopp”, and then the full stop of what they said comes late.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_written_stop_isnt_undone_by_a_late_full_stop() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopDot", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (1900, heard(".")), (2500, call("b", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        write(&glide, "stopp");
        let (_, b) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty(), "{b} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Google puts a noise and the word in the same piece.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_with_a_noise_in_it_counts() {
        for (n, said) in ["<noise> Stopp!", "Stopp! <noise>", "<noise>Stopp<noise>"].into_iter().enumerate() {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopNoise{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                Some("stopp") => vec![(700, heard(said)), (1800, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            say(&glide, "stopp", 300).await;
            let (_, b) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["press tab in 100"], "{said}: {b} {:#?}", bar(&ui));
        }
    }

    /// They say stop, and write what they want instead before Google has the word.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_stop_leaves_what_they_have_written_since() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopAfter", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
            Some("stopp") => vec![(1200, heard("Stopp"))],
            _ if words(msg) == Some("ladda om sidan") => vec![(1200, call("b", presses("f5")))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        write(&glide, "ladda om sidan");
        tokio::time::sleep(Duration::from_millis(4000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press tab in 100", "press f5 in 100"], "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// Something is new on the screen, and Glide looks at it as they begin to say “stopp”. That takes a
    /// while on a busy PC.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_picture_from_before_a_stop_isnt_sent_after_it() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "StopLook", |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(700, heard("Stopp"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| pictures_in(&log) == 1).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        pc.world().paint(0, [300, 300, 900, 600], 40);
        pc.world().a_look_takes = Duration::from_millis(1300);
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        assert_eq!(pictures_in(&log), 1, "{:#?}", sent(&log));
        // But they get to say something else, and then it goes.
        pc.world().a_look_takes = Duration::ZERO;
        say(&glide, "vad är det här", 900).await;
        until(|| pictures_in(&log) == 2).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Music plays while they say stop. No picture of what the last steps led to goes after that.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_picture_leaves_after_a_stop_over_music() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopOver", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
            Some("stopp") => vec![(900, heard("Stopp!"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        pc.world().paint(0, [300, 300, 900, 600], 40);
        say(&glide, "stopp", 3500).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pictures_in(&log), 1, "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// A built-in command is ended by “stopp”.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_built_in_command_is_stopped_too() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(9000), notepad));
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopLocal", |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(700, heard("Stopp"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        write(&glide, "öppna anteckningar");
        until(|| !done_on(&pc).is_empty()).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let said = bar(&ui);
        assert!(!said.iter().any(|text| text.contains("said something new") || text.starts_with("UNFINISHED")), "{said:#?}");
        assert_eq!(said.last().map(String::as_str), Some("Stopped. Still listening…"), "{said:#?}");
    }

    /// The line breaks in the middle of a task, and they write “stopp” while Glide connects again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_counts_while_the_line_is_being_mended() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopMend", move |n, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![(if n == 0 { 0 } else { 2500 }, json!({"setupComplete": {}}))],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab"))), (1500, json!("1011"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        pc.world().paint(0, [300, 300, 900, 600], 40);
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        write(&glide, "stopp");
        let stopped = Instant::now();
        tokio::time::sleep(Duration::from_millis(4000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let after = log.lock().unwrap().iter().filter(|(at, n, msg)| *n == 1 && *at > stopped && (words(msg).is_some() || is_a_picture(msg))).count();
        assert_eq!(after, 0, "{:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// “Avbryt” takes a question away. The bar has to say that the microphone is still on.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_says_that_it_listens_after_a_stop_to_a_question() {
        for (n, said) in ["Avbryt", "Stopp", "Nej, avbryt!"].into_iter().enumerate() {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), &format!("StopAsk{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("skicka") => vec![(300, heard("Skicka mejlet")), (340, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}])))],
                Some("nej") => vec![(700, heard(said))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "skicka", 200).await;
            let _question = asked(&ui).await;
            say(&glide, "nej", 300).await;
            when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(700)).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let texts: Vec<&str> = told.iter().filter_map(|e| if let UiEvent::Status { text, .. } = e { Some(text.as_str()) } else { None }).collect();
            assert_eq!(last_in_the_bar(&told), "Stopped. Still listening…", "{said}: {texts:#?}");
        }
    }

    /// They write something for Glide itself after “stopp”, and it's done.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_says_what_a_command_after_a_stop_led_to() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(500), notepad));
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopWritten", |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(700, heard("Stopp"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        write(&glide, "öppna anteckningar");
        until(|| !done_on(&pc).is_empty()).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let said = bar(&ui);
        assert!(!said.last().unwrap().starts_with("Stopped"), "{said:#?} {:?}", done_on(&pc));
    }

    /// Something for Glide itself comes after “stopp”, and the AI takes up what it was doing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_holds_when_they_ask_glide_itself_for_something() {
        for (n, said) in ["List workflows", "Hide numbers"].into_iter().enumerate() {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopItself{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                Some("stopp") => vec![(700, heard("Stopp"))],
                Some("nummer") => vec![(700, heard(said)), (2500, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            say(&glide, "stopp", 300).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            say(&glide, "nummer", 300).await;
            let (_, b) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["press tab in 100"], "{said}: {b} {:#?}", bar(&ui));
        }
    }

    /// They say that a workflow is to be run, regret it and write “stopp”.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_written_stop_ends_a_workflow_that_they_just_asked_for() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopFlow", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("kör") => vec![(1000, heard("Run workflow stop-flow"))],
            _ => vec![],
        }).await;
        write(&glide, "save workflow stop-flow [\"press f5\"]");
        until(|| bar(&ui).iter().any(|text| text.starts_with("REPLY Saved") || text.starts_with("ERROR"))).await;
        listen(&glide, &log).await;
        say(&glide, "kör", 300).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        write(&glide, "stopp");
        tokio::time::sleep(Duration::from_millis(3000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty(), "{:?} {:#?}", done_on(&pc), bar(&ui));
    }

    /// The microphone is turned off while the last steps are still ending.
    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_waited_for_after_a_stop_without_the_microphone() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopThink", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        pc.world().a_look_takes = Duration::from_millis(900);
        write(&glide, "stopp");
        tokio::time::sleep(Duration::from_millis(300)).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let told: Vec<UiEvent> = ui.try_iter().collect();
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_ne!(last_in_the_bar(&told), "Thinking…", "{:#?}", sent(&log));
    }

    /// They pick a number and say “stopp” to the question about it. Nothing is clicked, and Glide mustn't
    /// say that it was.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_click_on_a_number_isnt_told_as_done() {
        let pc = Desktop::default();
        let (tell, told) = std::sync::mpsc::channel();
        let desk = Desk {
            rt: tokio::runtime::Handle::current(),
            uia: Arc::new(Mutex::new(UiaClient::new(&pc))),
            pc: pc.clone(),
            overlay: OverlayHandle::spawn(false),
            last_target: Arc::default(),
            screen: Arc::default(),
            cancel: Arc::default(),
            person: Arc::default(),
            unwritten: Arc::default(),
            ui: Ui::new(tell, Arc::new(|| {})),
        };
        let save = UiaControlItem { name: "Spara".into(), role: "button".into(), left: 100.0, top: 100.0, w: 50.0, h: 20.0, x: 125.0, y: 110.0 };
        let numbers = NumberOverlayState { active: true, targets: vec![save], mon: Some(crate::made_up::SCREENS[0]), window: 100, shown: Some(Instant::now()) };
        let over = Arc::new(AtomicBool::new(false));
        let local = Local {
            cfg: Arc::new(Mutex::new(quietly(false))),
            desk,
            workflows: Arc::new(Mutex::new(WorkflowStore::load())),
            numbers: Arc::new(Mutex::new(numbers)),
            over: over.clone(),
        };
        let click = tokio::spawn(local.carry_out("klicka 1".into()));
        let _question = asked(&told).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        // What `end_the_job` does when they say it.
        over.store(true, Ordering::SeqCst);
        click.await.unwrap();
        let said = bar(&told);
        assert!(done_on(&pc).is_empty());
        assert!(!said.iter().any(|text| text.contains("Clicked #1")), "{said:#?}");
    }

    /// The buttons in a slow app take a moment to find, and they say “stopp” meanwhile. Then no numbers come up.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_numbers_come_up_after_a_stop() {
        for (name, stops) in [("NumbersStay", ""), ("NumbersSaid", "says"), ("NumbersWritten", "writes")] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("stopp") => vec![(300, heard("Stopp!"))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            pc.world().a_look_takes = Duration::from_millis(1500);
            write(&glide, "show numbers");
            tokio::time::sleep(Duration::from_millis(300)).await;
            match stops {
                "says" => say(&glide, "stopp", 200).await,
                "writes" => write(&glide, "stopp"),
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let come_up = told.iter().any(|event| matches!(event, UiEvent::NumbersActive(n) if *n > 0));
            assert_eq!(come_up, stops.is_empty(), "{name}");
            if !stops.is_empty() {
                let last = told.iter().rev().find_map(|event| if let UiEvent::Status { text, .. } = event { Some(text.as_str()) } else { None });
                assert_eq!(last, Some("Stopped. Still listening…"), "{name}");
            }
        }
    }

    /// The button for numbers works after a stop, too, and Escape ends the search for them.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_button_for_numbers_works_after_a_stop() {
        let pc = Desktop::default();
        let (glide, ui, _log) = glide_on(pc.clone(), quietly(true), "NumbersButton", |_, _| vec![]).await;
        let shows = || ui.try_iter().filter_map(|event| if let UiEvent::NumbersActive(n) = event { Some(n) } else { None }).last();
        glide.cancel_flag.store(true, Ordering::SeqCst);
        glide.cmd_tx.send(AppCommand::StopAll).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        glide.cmd_tx.send(AppCommand::ToggleNumbers).unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(shows(), Some(1));
        glide.cmd_tx.send(AppCommand::ToggleNumbers).unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(shows(), Some(0));
        pc.world().a_look_takes = Duration::from_millis(900);
        glide.cmd_tx.send(AppCommand::ToggleNumbers).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        glide.cancel_flag.store(true, Ordering::SeqCst);
        glide.cmd_tx.send(AppCommand::StopAll).unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(shows(), Some(0));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Music plays all the time, and Google doesn't tell when it hears someone. What they want after
    /// “stopp” comes before its words.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_they_want_after_a_stop_is_done_over_music_too() {
        for tells in [true, false] {
            let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopMusic{tells}"), move |_, msg| {
                let hears = |rest: Vec<(u64, Value)>| if tells { [(50, voice(true)), (600, voice(false))].into_iter().chain(rest).collect() } else { rest };
                match sound(msg).as_deref() {
                    _ if msg.get("setup").is_some() => vec![ready()],
                    Some("stopp") => hears(vec![(900, heard("Stopp"))]),
                    Some("ladda om") => hears(vec![(1100, call("a", presses("f5"))), (1300, heard("Ladda om sidan"))]),
                    _ => vec![],
                }
            }).await;
            listen(&glide, &log).await;
            glide.person.voice.begins(Instant::now());
            tokio::time::sleep(Duration::from_millis(2000)).await;
            glide.mic.send(MicEvent::LivePcm16("stopp".as_bytes().to_vec())).unwrap();
            tokio::time::sleep(Duration::from_millis(3000)).await;
            glide.mic.send(MicEvent::LivePcm16("ladda om".as_bytes().to_vec())).unwrap();
            let (_, a) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["press f5 in 100"], "{tells}: {a} {:#?}", bar(&ui));
        }
    }

    /// A sound after “stopp”, a call because of it, and then they begin to say something but turn off the
    /// microphone. Google never tells the end of that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_after_a_stop_doesnt_wait_for_ever() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopNeverWords", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(700, heard("Stopp"))],
            Some("host") => vec![(900, call("b", presses("f5")))],
            Some("eh") => vec![(100, voice(true))],
            _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(100, turn_over())],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        say(&glide, "host", 300).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        say(&glide, "eh", 400).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        tokio::time::sleep(Duration::from_millis(12_000)).await;
        let told: Vec<UiEvent> = ui.try_iter().collect();
        let is_answered = log.lock().unwrap().iter().any(|(_, _, msg)| answer(msg).is_some_and(|(id, _)| id == "b"));
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(is_answered && bar_is(&told) == crate::BarMode::Idle, "answered {is_answered}, the bar says {:?} {:#?}", last_in_the_bar(&told), sent(&log));
    }

    /// They stop it just as Google is about to hang up, so Glide connects anew at once. What they want
    /// instead is said meanwhile, and Google hears it a moment later than usual.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_they_want_after_a_stop_is_heard_while_glide_connects_again() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopGoodbye", move |n, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![(if n == 0 { 0 } else { 1500 }, json!({"setupComplete": {}}))],
            Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab"))), (400, json!({"goAway": {"timeLeft": "50s"}}))],
            _ if n == 0 && answer(msg).is_some() => vec![(400, call("a2", a_long_job()))],
            Some("stopp") => vec![(900, heard("Stopp!"))],
            // The words come just after what they led to.
            Some("ladda om") => vec![(1100, call("b", presses("f5"))), (1200, heard("Ladda om sidan"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        say(&glide, "stopp", 300).await;
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        say(&glide, "ladda om", 500).await;
        let (_, b) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).contains(&"press f5 in 100".to_string()), "{b} {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// The same without a new connection, when Google needs two seconds for the words.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_they_want_is_done_also_when_its_words_are_late() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let mut wrong = Vec::new();
        for (name, tells, stops) in [("StopSlowOne", false, true), ("StopSlowTwo", true, true), ("StopSlowThree", true, false)] {
            let pc = Desktop::default();
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("stopp") => vec![(700, heard("Stopp"))],
                Some("ladda om") => {
                    let told = if tells { vec![(100, voice(true)), (1300, voice(false))] } else { vec![] };
                    told.into_iter().chain([(3000, call("a", presses("f5"))), (3100, heard("Ladda om sidan"))]).collect()
                }
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            if stops {
                say(&glide, "stopp", 300).await;
                tokio::time::sleep(Duration::from_millis(2500)).await;
            }
            say(&glide, "ladda om", 900).await;
            let (_, a) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            if done_on(&pc) != ["press f5 in 100"] {
                wrong.push(format!("{name}: {a}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A cough after “stopp” gets the AI to ask for something. Then they say what they want, and what
    /// comes because of that waits together with it.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_call_from_before_the_words_is_thrown_away() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopCough2", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![(700, heard("Stopp"))],
            Some("host") => vec![(900, call("b", presses("f6")))],
            Some("ladda om") => vec![(1300, call("c", presses("f5"))), (1400, heard("Ladda om sidan"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stopp", 300).await;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        say(&glide, "host", 300).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        say(&glide, "ladda om", 700).await;
        let (_, c) = when(&log, answered("c")).await;
        let (_, b) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["press f5 in 100"], "b: {b} c: {c} {:#?}", bar(&ui));
    }

    /// What Google can only be told when the line is there again is a cough after the stop.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_says_that_it_stopped_after_an_ok() {
        use base64::Engine;
        let loud: Vec<u8> = (0..2400).flat_map(|i| (((i as f32 * 0.25).sin() * 10000.0) as i16).to_le_bytes()).collect();
        let ok = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": base64::engine::general_purpose::STANDARD.encode(loud)}}]}, "outputTranscription": {"text": "OK."}}});
        for (n, after) in [600, 1300, 2500].into_iter().enumerate() {
            let ok = ok.clone();
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopOk{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
                Some("stopp") => vec![(500, json!({"serverContent": {"interrupted": true}})), (900, heard("Stopp!")), (after, ok.clone()), (after + 100, json!({"serverContent": {"generationComplete": true}})), (after + 400, turn_over())],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            say(&glide, "stopp", 300).await;
            tokio::time::sleep(Duration::from_millis(4500)).await;
            let told: Vec<UiEvent> = ui.try_iter().collect();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let texts: Vec<&str> = told.iter().filter_map(|e| if let UiEvent::Status { text, .. } = e { Some(text.as_str()) } else { None }).collect();
            assert_eq!(texts.last(), Some(&"Stopped. Still listening…"), "{after}: {texts:?}");
        }
    }

    /// The AI draws a ring and waits until they have done what it shows. They write or say “stopp”.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_takes_the_drawing_away() {
        for aloud in [true, false] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopRing{aloud}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("visa") => vec![(300, heard("Visa var jag klickar")), (340, call("a", json!([
                    {"action": "circle", "target": "Nästa", "x": 300, "y": 300, "w": 100, "h": 50, "effect": "none"},
                    {"action": "wait", "target": "Nothing has this name 4711", "seconds": 20, "effect": "none"},
                ])))],
                Some("stopp") => vec![(700, heard("Stopp"))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "visa", 200).await;
            tokio::time::sleep(Duration::from_millis(1500)).await;
            match aloud {
                true => say(&glide, "stopp", 300).await,
                false => write(&glide, "stopp"),
            }
            when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let up = glide.overlay.drawing_is_up(None);
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(!up, "aloud {aloud}: {:#?} {:#?}", sent(&log), bar(&ui));
        }
    }

    /// They say what to do while Glide connects, regret it and write “stopp”. Google never gets to hear it.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_google_wasnt_ready_to_hear_isnt_sent_after_a_written_stop() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopUnsent", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![(1600, json!({"setupComplete": {}}))],
            Some("ladda om") => vec![(300, call("a", presses("f5"))), (400, heard("Ladda om sidan"))],
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        when(&log, |_, msg| msg.get("setup").map(drop)).await;
        say(&glide, "ladda om", 400).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        write(&glide, "stopp");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        // What they say after that is heard.
        say(&glide, "host", 300).await;
        when(&log, |_, msg| (sound(msg).as_deref() == Some("host")).then_some(())).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let is_heard = log.lock().unwrap().iter().any(|(_, _, msg)| sound(msg).as_deref() == Some("ladda om"));
        assert!(!is_heard && done_on(&pc).is_empty(), "{:?} {:#?} {:?}", done_on(&pc), sent(&log), bar(&ui));
    }

    /// “Stopp! Ladda om sidan.” in one breath, in the middle of a task. Google asks for the new thing just
    /// before, between or just after the words.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_and_what_they_want_may_come_in_one_breath() {
        let mut wrong = Vec::new();
        for (n, (first, asks, rest, words)) in [
            (1300, 1200, 1360, " Ladda om sidan."),
            (1300, 1330, 1360, " Ladda om sidan."),
            (1300, 1500, 1360, " Ladda om sidan."),
            (1300, 1200, 1360, "Ladda om sidan."),
            (1300, 1330, 1360, "Ladda om sidan."),
            (1300, 1500, 1360, "Ladda om sidan."),
        ].into_iter().enumerate() {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopBreath{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
                Some("stopp") => vec![(first, heard("Stopp!")), (asks, call("b", presses("f5"))), (rest, heard(words))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            say(&glide, "stopp", 700).await;
            let (_, b) = when(&log, answered("b")).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            if done_on(&pc) != ["press tab in 100", "press f5 in 100"] {
                wrong.push(format!("asked for at {asks}, then {words:?}: {:?} {b} {:?}", done_on(&pc), bar(&ui).last()));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The new thing is done before Google has put any of it into words. Then the bar can't say that it was stopped.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_bar_doesnt_say_stopped_when_what_they_wanted_instead_is_done() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "StopBar", move |_, msg| match sound(msg).as_deref() {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some("stopp") => vec![
                (80, json!({"voiceActivity": {"type": "ACTIVITY_START"}})),
                (900, json!({"voiceActivity": {"type": "ACTIVITY_END"}})),
                (1050, call("b", presses("f5"))),
                (1260, heard("Stopp!")),
                (1300, heard("Ladda om sidan.")),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "stopp", 700).await;
        when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let bar = bar(&ui);
        assert_eq!(done_on(&pc), ["press f5 in 100"], "{:#?}", sent(&log));
        assert_eq!(bar.last().map(String::as_str), Some("Heard: Ladda om sidan."), "{bar:?}");
    }

    /// “Stopp!”, a pause of about a second, and then what they want instead. Google tells that the first is over when
    /// they have just begun with the next, and has the word at the same time, or up to a second later.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_comes_a_second_after_a_stop_is_done() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let runs = [(1050, 1200, "Stopp!"), (1050, 1400, "Stopp!"), (1050, 1700, "Stopp"), (950, 1850, "Stopp!"), (1250, 1400, "Stopp"), (1250, 2200, "Stopp!"), (1500, 2400, "Stopp")].map(|(begins, words, stop)| tokio::spawn(async move {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("StopPause{begins}x{words}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", presses("tab")))],
                // It may come in two pieces.
                Some("stopp") if stop == "Stopp" => vec![(200, voice(true)), (words, heard(stop)), (words + 150, heard(" nu!")), (1200, voice(false))],
                Some("stopp") => vec![(200, voice(true)), (words, heard(stop)), (1200, voice(false))],
                Some("ladda om") => vec![(250, voice(true)), (1700, voice(false)), (1900, call("b", presses("f5"))), (1950, heard("Ladda om sidan."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            say(&glide, "stopp", 700).await;
            tokio::time::sleep(Duration::from_millis(begins - 700)).await;
            say(&glide, "ladda om", 1000).await;
            let (_, b) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            (done_on(&pc) != ["press tab in 100", "press f5 in 100"]).then(|| format!("began again at {begins}, words at {words}: {:?} {b} {:?}", done_on(&pc), bar(&ui)))
        }));
        let mut wrong = Vec::new();
        for run in runs {
            wrong.extend(run.await.unwrap());
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// They think for a second and change their mind, just before Google tells that the first sentence is over. The
    /// steps for that one wait, though they come at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_who_goes_on_after_a_second_is_waited_for() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let runs = [1050, 1150, 1250].map(|begins| tokio::spawn(async move {
            let pc = Desktop::default();
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), &format!("Pause{begins}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("spara") => vec![(200, voice(true)), (1300, heard("Klicka på Spara.")), (1300, voice(false)), (1330, call("a", presses("f6")))],
                Some("nej") => vec![(250, voice(true)), (3500, heard("Nej, vänta, ladda om sidan i stället.")), (3500, voice(false)), (3600, call("b", presses("f5")))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "spara", 700).await;
            tokio::time::sleep(Duration::from_millis(begins - 700)).await;
            say(&glide, "nej", 2800).await;
            when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            (done_on(&pc) != ["press f5 in 100"]).then(|| format!("began again at {begins}: {:?} {:#?}", done_on(&pc), sent(&log)))
        }));
        let mut wrong = Vec::new();
        for run in runs {
            wrong.extend(run.await.unwrap());
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The same without “stopp”: something else is wanted in the middle of a task.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_they_want_instead_is_done_whenever_the_ai_asks_for_it() {
        let mut wrong = Vec::new();
        for (n, asks) in [1200, 1330, 1500].into_iter().enumerate() {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("Middle{n}"), move |_, msg| match sound(msg).as_deref() {
                _ if msg.get("setup").is_some() => vec![ready()],
                Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", a_long_job()))],
                Some("ladda om") => vec![(asks, call("b", presses("f5"))), (1360, heard("Ladda om sidan i stället."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            tokio::time::sleep(Duration::from_millis(1200)).await;
            say(&glide, "ladda om", 700).await;
            let (_, b) = when(&log, answered("b")).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            if done_on(&pc) != ["press tab in 100", "press f5 in 100"] {
                wrong.push(format!("asked for at {asks}: {:?} {b} {:?}", done_on(&pc), bar(&ui).last()));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    // ------------------------------------------------------------ all screens

    /// Settings for an AI that sees all screens.
    fn sees_all(allow_all: bool) -> AppConfig {
        AppConfig { all_screens: Some(true), ..quietly(allow_all) }
    }

    /// A step on one of several screens.
    fn on_screen(n: usize, step: Value) -> Value {
        let mut step = step;
        step["screen"] = json!(n);
        step
    }

    /// The person writes a letter on screen 1, and wants something done in the chat on screen 2. The AI
    /// has seen it, and only gets the screens that have changed after that.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_sees_all_screens_and_clicks_on_any_of_them() {
        let pc = Desktop::default();
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("click") { w.after(100, |w| w.paint(1, [300, 300, 900, 600], 40)) }));
        let click = |x: u32| json!({"action": "click", "target": "Svara", "x": x, "y": 500, "effect": "none"});
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllSee", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(300, call("a", json!([on_screen(2, click(500))])))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(500, call("b", json!([on_screen(1, click(250)), on_screen(2, click(750))])))],
            _ => vec![],
        }).await;
        write(&glide, "svara i chatten");
        let (_, setup) = when(&log, |_, msg| msg.get("setup").map(|setup| setup.to_string())).await;
        assert!(setup.contains("You see all of them") && !setup.contains("switch_screen"), "{setup:.300}");
        let (_, first) = when(&log, answered("a")).await;
        assert!(!first.contains("The picture shows"), "each picture says which screen it is: {first}");
        when(&log, answered("b")).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 3520,635", "click 640,720", "click 4000,635"], "{:#?}", sent(&log));
        let labels = labels(&log);
        // The one in use comes last, with the words.
        assert_eq!(labels[..2], ["[Glide] Screen 2 of 2:", "[Glide] Screen 1 of 2, where the user works now:"]);
        // After a click there, that is where they work.
        assert_eq!(labels[2], "[Glide] Screen 2 of 2, where the user works now:");
        assert_eq!(labels.len(), 3, "nothing else has changed: {labels:#?}");
    }

    /// Nobody can tell which screen a place is on, so Glide doesn't guess.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_place_without_its_screen_is_never_guessed() {
        let pc = Desktop::default();
        let click = || json!({"action": "click", "x": 500, "y": 500, "effect": "none"});
        let tab = || json!({"action": "press", "text": "tab", "effect": "none"});
        let calls = [
            ("none", json!([click()]), "`screen` is missing"),
            ("third", json!([on_screen(1, click()), on_screen(3, click())]), "Step 2 (`click`): there is no screen 3. The PC has 2"),
            ("keys", json!([on_screen(2, tab()), click()]), "Step 2 (`click`): `screen` is missing"),
            ("switch", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}]), "you see all screens already"),
            // It has said it for the step before.
            ("again", json!([on_screen(2, click()), click()]), "Clicked"),
        ];
        let plays = calls.clone();
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllWhich", move |_, msg| match words(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            Some(words) => plays.iter().filter(|(id, ..)| words.ends_with(id)).map(|(id, steps, _)| (400, call(id, steps.clone()))).collect(),
            _ => vec![],
        }).await;
        for (id, _, why) in calls {
            write(&glide, &format!("gör {id}"));
            let (_, result) = when(&log, answered(id)).await;
            assert!(result.contains(why), "{id}: {result}");
        }
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 3520,635", "click 3520,635"], "{:#?}", sent(&log));
    }

    /// Someone who has something private on a screen chooses to show another one. It counts at once, while Glide
    /// only listens and in the middle of a task, and the AI goes on with what it can see.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_that_isnt_to_be_seen_never_leaves_the_pc() {
        for (n, chosen, shown) in [(0, ToShow::InUse, 0), (1, ToShow::One(0), 0), (2, ToShow::One(1), 1)] {
            for at_work in [false, true] {
                let pc = Desktop::default();
                let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), &format!("AllHide{n}{at_work}"), move |connection, msg| match () {
                    _ if msg.get("setup").is_some() => vec![ready()],
                    _ if connection == 0 && words(msg).is_some() => vec![(400, call("a", waits(2)))],
                    // It hears that it sees one screen at a time now, and still means what was on the other one.
                    _ if words(msg).is_some() => vec![(400, call("b", json!([on_screen(2 - shown, json!({"action": "click", "x": 500, "y": 500, "effect": "none"}))])))],
                    _ => vec![],
                }).await;
                match at_work {
                    true => write(&glide, "vänta på rapporten"),
                    false => listen(&glide, &log).await,
                }
                until(|| labels(&log).len() == 2).await;
                tokio::time::sleep(Duration::from_millis(900)).await;
                glide.cmd_tx.send(AppCommand::SelectScreen(chosen)).unwrap();
                something_private(&pc, 40);
                when(&log, |n, msg| (n == 1).then(|| msg.get("setup").map(drop)).flatten()).await;
                if !at_work {
                    write(&glide, "vad är det här?");
                }
                let (_, result) = when(&log, answered("b")).await;
                let _ = glide.cmd_tx.send(AppCommand::Shutdown);
                assert!(result.contains(&format!("you see screen {} now, and not screen {}", shown + 1, 2 - shown)), "{result}");
                assert!(done_on(&pc).is_empty());
                assert_eq!(labels(&log)[2..].iter().filter(|label| !label.is_empty()).count(), 0, "nothing more goes to the old one");
                assert_eq!(screens_shown(&log, 1), [shown], "{chosen:?} {at_work}: {:#?}", sent(&log));
            }
        }
    }

    /// Glide isn't sure about a click on screen 2, and the AI finds it in an enlarged part of that one.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_enlarged_part_says_which_screen_it_is_of() {
        let pc = Desktop::default();
        let mut looks = 0;
        pc.world().finds = Some(Box::new(move |words, at, _| {
            looks += 1;
            let at = at.unwrap_or_default();
            if looks > 1 { crate::made_up::found(crate::servers::How::Name, words, at) } else { crate::servers::Answer { several: 2, ..Default::default() } }
        }));
        let click = |x: u32, y: u32| json!([on_screen(2, json!({"action": "click", "target": "Gilla", "x": x, "y": y, "effect": "none"}))]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllClose", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(300, call("a", click(500, 500)))],
            // In the corner of the enlarged part.
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(500, call("b", click(0, 0)))],
            _ => vec![],
        }).await;
        write(&glide, "gilla det");
        let (_, first) = when(&log, answered("a")).await;
        assert!(first.contains("an enlarged part of screen 2") && first.contains("with `screen` 2"), "{first}");
        when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let labels = labels(&log);
        assert_eq!(labels.iter().filter(|label| *label == "[Glide] An enlarged part of screen 2:").count(), 1, "{labels:?}");
        let did = done_on(&pc);
        let at: Vec<i32> = did[0].trim_start_matches("click ").split(',').map(|n| n.parse().unwrap()).collect();
        assert!(at[0] > 2560 && at[0] < 3520 && at[1] > 95 && at[1] < 635, "up to the left of where it pointed first, and on that screen: {did:?}");
    }

    /// They begin to talk about what is on the other screen, where nothing has changed.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_hears_where_someone_works_when_they_begin_to_talk() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllTalk", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| labels(&log).len() == 2).await;
        pc.world().bring_id(200);
        tokio::time::sleep(Duration::from_millis(600)).await;
        say(&glide, "det här", 900).await;
        until(|| labels(&log).len() == 3).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(labels(&log)[2..], ["[Glide] Screen 2 of 2, where the user works now:"]);
    }

    /// One more screen is plugged in, and the AI has to know about it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_that_is_plugged_in_is_told_in_a_new_conversation() {
        let pc = Desktop::default();
        pc.world().screens.truncate(1);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllPlug", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        let (_, setup) = when(&log, |_, msg| msg.get("setup").map(|setup| setup.to_string())).await;
        assert!(setup.contains("The PC has one screen") && !setup.contains("You see all of them"), "{setup:.300}");
        assert_eq!(labels(&log), [""], "with one screen there is nothing to tell apart");
        pc.world().screens = crate::made_up::SCREENS.to_vec();
        let (_, setup) = when(&log, |n, msg| (n == 1).then(|| msg.get("setup").map(|setup| setup.to_string())).flatten()).await;
        assert!(setup.contains("The PC has 2 screens") && setup.contains("You see all of them"), "{setup:.300}");
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Live models like to ask for the same thing once more. The screen that they say for keys and for what
    /// they open is only a guess, and it's another one when they have seen what came of it.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_just_done_isnt_done_again_because_of_another_screen() {
        use crate::made_up::Window;
        let mut twice = Vec::new();
        for (n, step) in [json!({"action": "press", "text": "playpause", "effect": "none"}), json!({"action": "open", "text": "svt.se", "effect": "none"})].into_iter().enumerate() {
            let pc = Desktop::default();
            let browser = Window { id: 300, app: "browser.exe", pid: 1300, screen: 1, field: Some(("text", true)) };
            pc.world().apps.insert("svt.se".into(), (Duration::from_millis(50), browser));
            pc.world().leads_to = Some(Box::new(|w, _| w.paint(1, [300, 300, 900, 600], 40)));
            let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), &format!("AllTwice{n}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", json!([on_screen(1, step.clone())])))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(900, call("b", json!([on_screen(2, step.clone())])))],
                _ => vec![],
            }).await;
            write(&glide, "pausa det och visa nyheterna");
            when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            if done_on(&pc).len() != 1 {
                twice.push(done_on(&pc));
            }
        }
        assert!(twice.is_empty(), "{twice:?}");
    }

    /// The AI scrolls in the chat on screen 2 and writes a letter in the document on screen 1. That is as thin
    /// as a cursor, and it still has to see it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_sees_what_was_written_on_the_screen_where_the_keyboard_is() {
        let pc = Desktop::default();
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("type") { w.paint(0, [600, 600, 14, 20], 0) }));
        let steps = json!([
            on_screen(2, json!({"action": "scroll", "dy": 600, "effect": "none"})),
            on_screen(1, json!({"action": "type", "text": "5", "effect": "none"})),
        ]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllDigit", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", steps.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "bläddra i chatten och skriv 5 i brevet");
        let (_, result) = when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().typed.get(&100).map(String::as_str), Some("5"), "{result}");
        assert!(!result.contains("The last pictures still show how it looks"), "{result} {:#?}", sent(&log));
    }

    /// “Gå tre bilder framåt.” The button is in a remote control on screen 2, and the pictures are on screen 1.
    /// The AI sees both, and clicks until it has come to the third one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_that_changes_the_other_screen_isnt_in_vain() {
        let pc = Desktop::default();
        let mut shade = 40u8;
        pc.world().leads_to = Some(Box::new(move |w, did| if did.starts_with("click") {
            shade += 40;
            w.paint(0, [300, 300, 1900, 900], shade);
        }));
        let click = json!([on_screen(2, json!({"action": "click", "target": "Nästa", "x": 500, "y": 500, "effect": "none"}))]);
        let (screen, mut calls) = (pc.clone(), 0);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllRemote", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_none() && answer(msg).is_none() => vec![],
            _ if done_on(&screen).len() == 3 || calls == 7 => vec![(300, says("Klart."))],
            _ => {
                calls += 1;
                vec![(900, call(&format!("c{calls}"), click.clone()))]
            }
        }).await;
        write(&glide, "gå tre bilder framåt");
        until(|| done_on(&pc).len() == 3 || sent(&log).iter().any(|sent| sent.contains("answer c7"))).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 3, "{:#?}", sent(&log));
    }

    /// The first click is done, and the second one needs a closer look, since the AI points between two. It sends
    /// both again, with the second place in the enlarged picture. A third “Svara” is in the middle of screen 2.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_place_in_the_enlarged_picture_comes_first_in_its_call() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, exact| {
            let Some((x, y)) = at.filter(|_| words == "Svara") else { return at.map_or_else(Answer::default, |at| found(How::Name, words, at)) };
            let reach = if exact { 58 } else { 288 };
            let far = |(a, b): &(i32, i32)| (a - x).abs() + (b - y).abs();
            let mut near: Vec<_> = [(3000, 400), (3080, 400), (3520, 635)].into_iter().filter(|(a, b)| (a - x).abs() <= reach && (b - y).abs() <= reach / 2).collect();
            near.sort_by_key(far);
            match near[..] {
                [one, other, ..] if far(&other) - far(&one) < 20 => Answer { several: 2, ..Default::default() },
                [one, ..] => found(How::Name, words, one),
                [] => Answer::default(),
            }
        }));
        let copy = || on_screen(1, json!({"action": "click", "target": "Kopiera", "x": 500, "y": 500, "effect": "none"}));
        let reply = |x: u32, y: u32| on_screen(2, json!({"action": "click", "target": "Svara", "x": x, "y": y, "effect": "none"}));
        // 431, 501 in a picture of 100..400 and 132..432 is right on the first one.
        let (first, again) = (json!([copy(), reply(250, 282)]), json!([copy(), reply(431, 501)]));
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllBoth", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", first.clone()))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1500, call("b", again.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "kopiera det och svara på det första");
        let (_, first) = when(&log, answered("a")).await;
        assert!(first.contains("Clicked “Kopiera”") && first.contains("an enlarged part of screen 2"), "{first}");
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!done_on(&pc).contains(&"click 3520,635".to_string()), "that is another one: {:?} {second}", done_on(&pc));
    }

    /// The AI leaves out the screen for the wheel, right after something has been opened on the other one.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_wheel_after_an_app_isnt_for_the_screen_of_an_earlier_click() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let browser = Window { id: 300, app: "browser.exe", pid: 1300, screen: 1, field: Some(("text", true)) };
        pc.world().apps.insert("svt.se".into(), (Duration::from_millis(50), browser));
        let steps = json!([
            on_screen(1, json!({"action": "click", "target": "Spara", "x": 500, "y": 500, "effect": "none"})),
            {"action": "open", "text": "svt.se", "effect": "none"},
            {"action": "scroll", "dy": 600, "effect": "none"},
        ]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllWheel", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", steps.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "spara och visa nyheterna längre ner");
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(pc.world().pointer.0 >= 2560, "it turned in the letter: {:?} {result}", done_on(&pc));
    }

    /// The same as for both in one call, but the AI sends them right after one another in two calls.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_on_the_other_screen_doesnt_end_the_enlarged_picture() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, exact| {
            let Some((x, y)) = at.filter(|_| words == "Svara") else { return at.map_or_else(Answer::default, |at| found(How::Name, words, at)) };
            let reach = if exact { 58 } else { 288 };
            let far = |(a, b): &(i32, i32)| (a - x).abs() + (b - y).abs();
            let mut near: Vec<_> = [(3000, 400), (3080, 400), (3520, 635)].into_iter().filter(|(a, b)| (a - x).abs() <= reach && (b - y).abs() <= reach / 2).collect();
            near.sort_by_key(far);
            match near[..] {
                [one, other, ..] if far(&other) - far(&one) < 20 => Answer { several: 2, ..Default::default() },
                [one, ..] => found(How::Name, words, one),
                [] => Answer::default(),
            }
        }));
        let copy = || on_screen(1, json!({"action": "click", "target": "Kopiera", "x": 500, "y": 500, "effect": "none"}));
        let reply = |x: u32, y: u32| on_screen(2, json!({"action": "click", "target": "Svara", "x": x, "y": y, "effect": "none"}));
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllParallel", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", json!([reply(250, 282)])))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1500, call("b", json!([copy()]))), (1520, call("c", json!([reply(431, 501)])))],
            _ => vec![],
        }).await;
        write(&glide, "kopiera det och svara på det första");
        when(&log, answered("a")).await;
        let (_, second) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!done_on(&pc).contains(&"click 3520,635".to_string()), "that is another one: {:?} {second}", done_on(&pc));
    }

    /// Two calls at once, one for each screen. The one on screen 2 needs a closer look, and that says nothing about
    /// the button on screen 1. The AI is told that the enlarged picture is of screen 1, and would point in that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_closer_look_at_screen_2_doesnt_hold_back_a_click_on_screen_1() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, _| {
            if words != "Gilla" {
                return at.map_or_else(Answer::default, |at| found(How::Name, words, at));
            }
            std::thread::sleep(Duration::from_millis(900));
            Answer { several: 2, ..Default::default() }
        }));
        let click = |n: usize, target: &str| json!([on_screen(n, json!({"action": "click", "target": target, "x": 500, "y": 500, "effect": "none"}))]);
        let (likes, saves) = (click(2, "Gilla"), click(1, "Spara"));
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllHeld", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", likes.clone())), (650, call("b", saves.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "gilla det i chatten och spara brevet");
        let (_, first) = when(&log, answered("a")).await;
        assert!(first.contains("an enlarged part of screen 2"), "{first}");
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!second.contains("an enlarged part of screen 1"), "{second}");
        assert_eq!(done_on(&pc), ["click 1280,720"], "{second}");
    }

    /// What the AI pointed at in the enlarged part of screen 2 is grey. Then it asks for something on screen 1, and
    /// happens to give the same numbers.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_numbers_on_another_screen_are_another_click() {
        use crate::made_up::{found, in_grey};
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, exact| match at.unwrap_or_default() {
            (x, _) if x >= 2560 && !exact => Answer { several: 3, ..Default::default() },
            at if at.0 >= 2560 => in_grey(found(How::Name, words, at)),
            at => found(How::Name, words, at),
        }));
        let click = |n: usize, x: u32, y: u32| json!([on_screen(n, json!({"action": "click", "target": "Ta bort", "x": x, "y": y, "effect": "none"}))]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllNumbers", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click(2, 800, 250)))],
            Some(("a", _)) => vec![(600, call("b", click(2, 520, 510)))],
            Some(("b", _)) => vec![(600, call("c", click(1, 520, 510)))],
            _ => vec![],
        }).await;
        write(&glide, "ta bort räkningen från Lund");
        let (_, second) = when(&log, answered("b")).await;
        let (_, third) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(second.contains("greyed out"), "{second}");
        assert_eq!(done_on(&pc), ["click 1331,734"], "{third}");
    }

    /// Two calls at once. “Skicka” on screen 2 is grey, and that says nothing about the button on screen 1.
    #[tokio::test(flavor = "multi_thread")]
    async fn something_grey_on_screen_2_doesnt_hold_back_a_click_on_screen_1() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        for (name, n, does) in [("AllGrey", 1, vec!["click 1280,720"]), ("AllGreySame", 2, vec![])] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(|words, at, _| {
                let it = found(How::Name, words, at.unwrap_or_default());
                if words == "Skicka" { in_grey(it) } else { it }
            }));
            let click = |n: usize, target: &str| json!([on_screen(n, json!({"action": "click", "target": target, "x": 500, "y": 500, "effect": "none"}))]);
            let (sends, saves) = (click(2, "Skicka"), click(n, "Spara"));
            let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", sends.clone())), (650, call("b", saves.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "skicka svaret i chatten och spara brevet");
            let (_, first) = when(&log, answered("a")).await;
            let (_, second) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(first.contains("greyed out"), "{first}");
            assert_eq!(done_on(&pc), does, "{name}: {second}");
        }
    }

    /// A chat is opened and something is written in it. The AI first says screen 1 for that, and asks for all of
    /// it once more with screen 2, where it sees the chat now.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_isnt_written_twice_because_of_another_screen() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let chat = Window { id: 300, app: "teams.exe", pid: 1300, screen: 1, field: Some(("text", true)) };
        pc.world().apps.insert("teams".into(), (Duration::from_millis(50), chat));
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("press ctrl+n") {
            w.windows[0].field = Some(("a new message", true));
            w.paint(1, [300, 300, 900, 600], 40);
        }));
        let steps = |n: usize| json!([
            on_screen(n, json!({"action": "open", "text": "teams", "effect": "none"})),
            on_screen(n, json!({"action": "press", "text": "ctrl+n", "effect": "none"})),
            on_screen(n, json!({"action": "type", "text": "Hej", "effect": "none"})),
            on_screen(n, json!({"action": "press", "text": "enter", "effect": "none"})),
        ]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllMessage", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", steps(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(900, call("b", steps(2)))],
            _ => vec![],
        }).await;
        write(&glide, "skriv hej i teams");
        let (_, first) = when(&log, answered("a")).await;
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().typed.get(&300).map(String::as_str), Some("Hej"), "{first} {second}");
    }

    /// Something thin is written on screen 1, and then a click on screen 2 leads to nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_in_vain_doesnt_hide_what_was_written_before_it() {
        let pc = Desktop::default();
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("type") { w.paint(0, [600, 600, 14, 20], 0) }));
        let steps = json!([
            on_screen(1, json!({"action": "type", "text": "5", "effect": "none"})),
            on_screen(2, json!({"action": "click", "target": "Uppdatera", "x": 500, "y": 500, "effect": "none"})),
        ]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllThin", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", steps.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "skriv 5 i brevet och uppdatera chatten");
        let (_, result) = when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let after = labels(&log).split_off(2);
        assert!(after.iter().any(|label| label.contains("Screen 1")), "{after:?} {result}");
    }

    /// The person goes to the chat on screen 2 and says “svara hej”. The AI sees where they work now.
    #[tokio::test(flavor = "multi_thread")]
    async fn keys_go_where_the_person_works_when_they_begin_to_talk() {
        let pc = Desktop::default();
        let writes = json!([on_screen(2, json!({"action": "type", "text": "hej", "effect": "none"}))]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "AllGoes", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => vec![(2400, heard("Svara hej")), (3600, call("a", writes.clone()))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| labels(&log).len() == 2).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        pc.world().bring_id(200);
        say(&glide, "svara", 900).await;
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().typed.get(&200).map(String::as_str), Some("hej"), "{result} {:#?}", sent(&log));
    }

    /// An AI that asks for a click on each screen in two calls at once gets both done, in order and where it said.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_calls_at_once_go_to_their_own_screens() {
        let pc = Desktop::default();
        pc.world().names.insert((1280, 720), "Öppna");
        pc.world().names.insert((3520, 635), "Öppna");
        pc.world().names.insert((3904, 635), "Öppna");
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("click") { let screen = usize::from(did.starts_with("click 3") || did.starts_with("click 4")); w.paint(screen, [300, 300, 900, 600], 40) }));
        let click = |n: usize, x: u32| json!([on_screen(n, json!({"action": "click", "target": "Öppna", "x": x, "y": 500, "effect": "none"}))]);
        let (glide, _ui, log) = glide_as_set(pc.clone(), sees_all(false), "AllTwo", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click(2, 500))), (610, call("b", click(1, 500))), (620, call("c", click(2, 700)))],
            _ => vec![],
        }).await;
        write(&glide, "öppna alla tre");
        let (_, result) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 3520,635", "click 1280,720", "click 3904,635"], "{result} {:#?}", sent(&log));
    }

    /// They choose it while the pictures wait for Google to be ready.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_hidden_before_google_is_ready_never_leaves_the_pc() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "HideReady", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![(2500, json!({"setupComplete": {}}))],
            _ => vec![],
        }).await;
        write(&glide, "vad är det här?");
        when(&log, |_, msg| msg.get("setup").map(drop)).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        glide.cmd_tx.send(AppCommand::SelectScreen(ToShow::InUse)).unwrap();
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let labels = labels(&log);
        assert!(!labels.iter().any(|label| label.contains("Screen 2")), "{labels:?}");
    }

    /// “Öppna anteckningar och skriv hej.” Notepad is open on screen 2 already, where an AI that sees all screens can
    /// see it. It comes forward just after they have stopped talking, and the AI sees that and only writes.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_writes_in_what_came_forward_on_the_other_screen() {
        use crate::made_up::Window;
        let mut wrote = Vec::new();
        for all_screens in [Some(false), Some(true)] {
            let pc = Desktop::default();
            let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 1, field: Some(("text", true)) };
            pc.world().windows.insert(1, notepad.clone());
            pc.world().apps.insert("notepad".into(), (Duration::from_millis(1500), notepad));
            let writes = json!([{"action": "press", "text": "ctrl+n", "effect": "none"}, {"action": "type", "text": "hej", "effect": "none"}]);
            pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("press") { w.paint(1, [200, 0, 300, 40], 90) }));
            let cfg = AppConfig { all_screens, ..quietly(true) };
            let (glide, _ui, log) = glide_on(pc.clone(), cfg, &format!("EarlyThere{all_screens:?}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                // They talk for 1.2 s, and the AI answers 2.5 s after that.
                _ if sound(msg).is_some() => vec![(2300, heard("Öppna anteckningar och skriv hej")), (3700, call("a", writes.clone()))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            until(|| glide_core::app_index::cached_app_count() > 0).await;
            glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
            say(&glide, "öppna", 1200).await;
            let (_, result) = when(&log, answered("a")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            wrote.push((all_screens, pc.world().typed.get(&300).cloned().unwrap_or_default(), result, sent(&log)));
        }
        assert!(wrote.iter().all(|(_, typed, ..)| typed == "hej"), "{wrote:#?}");
    }

    /// The taskbar hides, or the live captions of Windows take a strip of the screen. No screen has been plugged in or taken
    /// away, and the AI knows nothing about that strip, so the conversation goes on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_conversation_goes_on_when_the_taskbar_hides() {
        let pc = Desktop::default();
        pc.world().screens.truncate(1);
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "Taskbar", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        pc.world().screens[0].work_height = 1440;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let begun = log.lock().unwrap().iter().filter(|(_, _, msg)| msg.get("setup").is_some()).count();
        assert_eq!(begun, 1, "{:#?}", sent(&log));
    }

    /// They turn on the microphone, go to the other screen and begin to talk, all before Google is ready.
    #[tokio::test(flavor = "multi_thread")]
    async fn they_never_work_on_two_screens_at_once() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "TwoInUse", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![(3000, json!({"setupComplete": {}}))],
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        when(&log, |_, msg| msg.get("setup").map(drop)).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        pc.world().bring_id(200);
        tokio::time::sleep(Duration::from_millis(500)).await;
        say(&glide, "vad är det här", 1000).await;
        until(|| !labels(&log).is_empty()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let in_use: Vec<String> = labels(&log).into_iter().filter(|label| label.contains("works now")).collect();
        assert_eq!(in_use, ["[Glide] Screen 2 of 2, where the user works now:"], "{:?}", labels(&log));
    }

    /// Something private comes up on every screen.
    fn something_private(pc: &Desktop, shade: u8) {
        for screen in 0..2 {
            pc.world().paint(screen, [300, 300, 900, 600], shade);
        }
    }

    /// Which screen each picture is of, for an AI that gets no line about it.
    fn screens_shown(log: &Log, connection: usize) -> Vec<usize> {
        let log = log.lock().unwrap();
        let pictures = log.iter().filter(|(_, n, msg)| *n == connection && is_a_picture(msg));
        let of = |msg: &Value| {
            use base64::Engine;
            let data = parts(msg).find_map(|part| part["inlineData"]["data"].as_str()).unwrap();
            let jpeg = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
            // The height stands right after the marker for the frame. The made-up screens aren't equally high.
            let at = jpeg.windows(2).position(|two| two == [0xff, 0xc0] || two == [0xff, 0xc2]).unwrap();
            let height = i32::from(jpeg[at + 5]) * 256 + i32::from(jpeg[at + 6]);
            crate::made_up::SCREENS.iter().position(|mon| mon.height / 8 == height).unwrap()
        };
        pictures.map(|(_, _, msg)| of(msg)).collect()
    }

    /// They hide screen 2 just as the first pictures are being taken. A new conversation begins at once, and those pictures
    /// are for the old one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_conversation_gets_no_pictures_from_the_old_one() {
        let pc = Desktop::default();
        pc.world().a_look_takes = Duration::from_millis(900);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "OldLook", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        until(|| pc.world().pictures > 0).await;
        glide.cmd_tx.send(AppCommand::SelectScreen(ToShow::InUse)).unwrap();
        when(&log, |n, msg| (n == 1).then(|| msg.get("setup").map(drop)).flatten()).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let shown = screens_shown(&log, 1);
        assert!(!shown.contains(&1), "it sees one screen at a time, and got pictures of {shown:?}: {:?}", labels(&log));
    }

    /// One more screen, below the others.
    fn a_third() -> MonitorRect {
        MonitorRect { index: 2, primary: false, x: 0, y: 1440, width: 1600, height: 1200, work_x: 0, work_y: 1440, work_width: 1600, work_height: 1200 }
    }

    /// three screens, a film on one of them, and only what has changed goes again.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_what_has_changed_goes_again_with_three_screens() {
        let pc = Desktop::default();
        pc.world().screens.push(a_third());
        pc.world().film = Some((1, [300, 300, 900, 500]));
        let click = |screen: usize, x: u32| json!([on_screen(screen, json!({"action": "click", "x": x, "y": 200, "effect": "none"}))]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "ThreeFilm", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(700, call("a", click(1, 200)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(700, call("b", click(1, 700)))],
            _ => vec![],
        }).await;
        write(&glide, "klicka där");
        let (_, first) = when(&log, answered("a")).await;
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let labels = labels(&log);
        assert_eq!(labels, [
            "[Glide] Screen 2 of 3:", "[Glide] Screen 3 of 3:", "[Glide] Screen 1 of 3, where the user works now:",
            "[Glide] Screen 2 of 3. The user still works on screen 1, which looks as before:",
            "[Glide] Screen 2 of 3. The user still works on screen 1, which looks as before:",
        ], "{first} / {second}");
        assert!(first.contains("Nothing on screen 1 changed after that"), "{first}");
        assert_eq!(done_on(&pc), ["click 512,288", "click 1792,288"]);
    }

    /// the person goes to the other screen while something is done for them.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ai_hears_where_they_went_during_the_steps() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "GoesThere", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(200, call("a", json!([on_screen(1, json!({"action": "wait", "target": "Nothing has this name 4711", "seconds": 2, "effect": "none"}))])))],
            _ => vec![],
        }).await;
        write(&glide, "vänta");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        pc.world().bring_id(200);
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(labels(&log)[2..], ["[Glide] Screen 2 of 2, where the user works now:"], "{result}");
    }

    /// nobody has been told yet, so Google only gets the one in use, also while they talk and after steps.
    #[tokio::test(flavor = "multi_thread")]
    async fn google_only_gets_the_screen_in_use_until_they_have_been_told() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "NotTold", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(200, call("a", waits(1)))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        something_private(&pc, 40);
        say(&glide, "vad", 900).await;
        something_private(&pc, 90);
        write(&glide, "vad är det här?");
        when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let shown = screens_shown(&log, 0);
        assert!(shown.len() >= 2 && shown.iter().all(|screen| *screen == 0), "{shown:?}");
    }

    /// they are told in the middle of a task, and choose all screens. This conversation goes on as it began.
    #[tokio::test(flavor = "multi_thread")]
    async fn all_screens_are_shown_when_the_next_conversation_begins() {
        let pc = Desktop::default();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "ToldLate", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("ett") => vec![(200, call("a", waits(1)))],
            _ if answer(msg).is_some() => vec![(200, says("Klart."))],
            _ => vec![],
        }).await;
        write(&glide, "ett");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        glide.cmd_tx.send(AppCommand::SelectScreen(ToShow::All)).unwrap();
        something_private(&pc, 40);
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        write(&glide, "två");
        when(&log, |n, msg| (n == 1).then(|| words(msg).map(drop)).flatten()).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(screens_shown(&log, 0).iter().all(|screen| *screen == 0));
        assert_eq!(screens_shown(&log, 1), [1, 0]);
    }

    /// One thin letter was written when the person took over. The AI has to see that it's there.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_letter_from_before_they_took_over_is_shown() {
        let pc = Desktop::default();
        pc.world().screens.truncate(1);
        pc.world().as_it_types = Some(Box::new(|w| {
            w.paint(0, [800, 500, 8, 40], 0);
            w.person_presses();
        }));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "OneLetter", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(900, call("a", json!([{"action": "type", "text": "lista", "effect": "none"}])))],
            _ => vec![],
        }).await;
        write(&glide, "skriv lista");
        let (_, result) = when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().typed.get(&100).map(String::as_str), Some("l"), "{result}");
        assert_eq!(labels(&log).len(), 2, "{result}");
    }

    /// Screen 2 is gone for a moment, as when it wakes up or its cable is loose, just as Glide looks. It's back when the AI asks for
    /// a click there, and that isn't done on screen 1.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_never_lands_on_another_screen_when_one_was_gone_for_a_moment() {
        let pc = Desktop::default();
        let click = json!([on_screen(2, json!({"action": "click", "x": 500, "y": 500, "effect": "none"}))]);
        let (glide, _ui, log) = glide_on(pc.clone(), sees_all(true), "Wiggles", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(200, call("a", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1500, call("b", click.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "svara i chatten");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        pc.world().screens.truncate(1);
        pc.world().paint(0, [100, 100, 500, 300], 40);
        when(&log, answered("a")).await;
        pc.world().screens = crate::made_up::SCREENS.to_vec();
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!done_on(&pc).contains(&"click 1280,720".to_string()), "that is on screen 1: {:?} {result} {:#?}", done_on(&pc), sent(&log));
    }

    /// Something for Glide itself, said in the middle of a task.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_for_glide_itself_is_done_also_in_the_middle_of_a_task() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "Itself", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("vänta") => vec![(300, heard("Vänta på listan")), (302, call("a", waits(20)))],
            _ if sound(msg).as_deref() == Some("lista") => vec![(300, heard("List workflows"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "vänta", 200).await;
        tokio::time::sleep(Duration::from_millis(3000)).await;
        say(&glide, "lista", 200).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let said = bar(&ui);
        assert!(said.iter().any(|s| s.starts_with("REPLY") && s.contains("workflows")), "{said:#?} {:#?}", sent(&log));
    }

    /// The line is down for a few seconds, and someone says something all of it in that time.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_said_while_the_line_is_down_is_heard() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "Down", |n, msg| match () {
            _ if n == 0 && msg.get("setup").is_some() => vec![ready(), (700, json!("1011"))],
            // This one never gets ready.
            _ if n == 1 && msg.get("setup").is_some() => vec![(3500, json!("1011"))],
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        say(&glide, "öppna word", 700).await;
        when(&log, |n, msg| (n == 2 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let got = log.lock().unwrap().iter().any(|(_, _, msg)| sound(msg).as_deref() == Some("öppna word"));
        assert!(got, "nobody heard it: {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// The line breaks while the AI is saying something aloud.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_spoken_answer_that_a_broken_line_cut_off_is_finished() {
        let (glide, ui, log) = glide_on(Desktop::default(), quietly(true), "Half", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && sound(msg).is_some() => vec![
                (300, heard("Vad är klockan i Tokyo?")),
                (600, piece("Klockan i Tokyo ")),
                (900, piece("är ")),
                (1000, json!("1011")),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "tid", 200).await;
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let again = log.lock().unwrap().iter().any(|(_, n, msg)| *n == 1 && words(msg).is_some_and(|w| w.contains("Tokyo")));
        assert!(again, "nobody finished it: {:#?} {:#?}", sent(&log), bar(&ui));
    }

    /// A question is up when the connection breaks, and then the person says no.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_no_is_never_told_to_a_connection_that_didnt_ask() {
        let (glide, ui, log) = glide_as_set(Desktop::default(), quietly(false), "No", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && sound(msg).is_some() => vec![
                (300, heard("Skicka det")),
                (302, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}]))),
                (1500, json!("1011")),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "skicka det", 200).await;
        when(&log, |n, msg| (n == 1 && msg.get("setup").is_some()).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let question = ui.try_iter().find_map(|event| match event {
            UiEvent::ApprovalNeeded(question) => Some(question),
            _ => None,
        });
        question.expect("it asks first").reply.send(false).unwrap();
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(!log.lock().unwrap().iter().any(|(_, n, msg)| *n == 1 && answer(msg).is_some()), "{:#?}", sent(&log));
        // It hears about it with the next thing.
        write(&glide, "vad hände?");
        when(&log, |_, msg| words(msg).filter(|w| w.contains("vad hände?") && w.contains("some steps were stopped")).map(drop)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The AI says something short, and half a second later comes the real answer, with a
    /// pause in the middle.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_whole_answer_is_shown() {
        let (glide, ui, log) = glide_with_a_stand_in("WholeAnswer", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(0, call("a", waits(1))), (900, piece("Let me look. "))],
            _ if answer(msg).is_some() => vec![
                (0, says("One moment.")),
                (450, piece("The invoice is not paid. It is due ")),
                (1300, piece("on Friday.")),
                (1500, turn_over()),
            ],
            _ => vec![],
        }).await;
        write(&glide, "is the invoice paid?");
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // On a slow PC, there is no telling where one answer ends and the next begins.
        assert!(shown_answer(&ui).ends_with("The invoice is not paid. It is due on Friday."), "{}", shown_answer(&ui));
    }

    /// Two things that need no AI are written while it does something. The second one doesn't
    /// end the first before that has even begun.
    #[tokio::test(flavor = "multi_thread")]
    async fn all_that_is_written_meanwhile_is_done() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), AppConfig::default(), "Meanwhile", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("wait for it") => vec![(0, call("a", waits(5)))],
            _ => vec![],
        }).await;
        write(&glide, "wait for it");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        write(&glide, "skrolla ner");
        write(&glide, "skrolla upp");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 2, "{:?} {:#?}", done_on(&pc), bar(&ui));
    }

    /// Two things written right after each other, while Glide is still at the first task.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_written_quickly_comes_in_order() {
        for round in 0..4 {
            let (glide, _ui, log) = glide_with_a_stand_in(&format!("Order{round}"), |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg) == Some("first") => vec![(0, call("a", waits(20)))],
                _ => vec![],
            }).await;
            write(&glide, "first");
            when(&log, |_, msg| words(msg).map(drop)).await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            write(&glide, "second");
            tokio::time::sleep(Duration::from_millis(round * 6)).await;
            write(&glide, "third");
            when(&log, |_, msg| words(msg).filter(|w| w.contains("third")).map(drop)).await;
            when(&log, |_, msg| words(msg).filter(|w| w.contains("second")).map(drop)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let order: Vec<String> = log.lock().unwrap().iter().filter_map(|(_, _, msg)| words(msg).map(str::to_string)).collect();
            assert_eq!(order, ["first", "second", "third"], "{:#?}", sent(&log));
        }
    }

    /// The AI works on the other screen, and someone coughs between two of its calls.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cough_between_two_calls_leaves_the_ai_on_its_screen() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let pc = Desktop::default();
        let mut begun = false;
        let (glide, _ui, log) = glide_as_set(pc.clone(), quietly(true), "Cough", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Stäng rutan på den andra skärmen", 500);
                plays.push((2300, call("a", json!([{"action": "switch_screen", "screen": 2, "effect": "none"}]))));
                plays
            }
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                (200, voice(true)),
                (900, voice(false)),
                (2300, call("b", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}]))),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 3520,635"], "{result}");
    }

    /// The AI sends the same click once more while the first one is being looked for. That was
    /// before it got the enlarged picture.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_call_from_before_the_enlarged_picture_isnt_about_it() {
        use crate::servers::Answer;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| {
            std::thread::sleep(Duration::from_millis(900));
            Answer::default()
        }));
        let click = |x: u32, reason: &str| json!([{"action": "click", "target": "gear icon", "x": x, "y": 200, "effect": "none", "reason": reason}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Early", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click(800, "Open it"))), (1100, call("b", click(812, "Opening it")))],
            _ => vec![],
        }).await;
        write(&glide, "change the colours on this page for me");
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty() && result.contains("before the enlarged picture"), "{:?}: {result}", done_on(&pc));
    }

    /// It asks for some keys, too, before it gets the enlarged picture. Those were for what the click leads to, so they
    /// aren't pressed. And what it points at in that picture is still what is clicked.
    #[tokio::test(flavor = "multi_thread")]
    async fn keys_from_before_the_enlarged_picture_dont_end_it() {
        use crate::servers::Answer;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| {
            std::thread::sleep(Duration::from_millis(900));
            Answer::default()
        }));
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "KeysToo", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![
                (600, call("a", json!([{"action": "click", "target": "gear icon", "x": 800, "y": 200, "effect": "none"}]))),
                (1100, call("b", json!([{"action": "press", "text": "f5", "effect": "none"}]))),
            ],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(500, call("c", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}])))],
            _ => vec![],
        }).await;
        write(&glide, "change the colours on this page for me");
        let (_, result) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 2048,288"], "{result} {:#?}", sent(&log));
    }

    /// The AI wants the three dots at (300, 300), which nobody has given a name, and points
    /// right at them in the enlarged picture. Another button is called “Mer” in the middle of
    /// the whole screen.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_place_in_the_enlarged_picture_isnt_taken_for_one_on_the_whole_screen() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, exact| {
            let reach = if exact { 77 } else { 384 };
            match at {
                Some((x, y)) if (x - 1290).abs() <= reach && (y - 700).abs() <= reach / 2 => found(How::Name, words, (1290, 700)),
                _ => Answer::default(),
            }
        }));
        let click_at = |x: u32, y: u32| json!([{"action": "click", "target": "Mer", "x": x, "y": y, "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "More", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click_at(300, 300)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(600, call("b", click_at(505, 495)))],
            _ => vec![],
        }).await;
        write(&glide, "show me more about the first one");
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // Right on the dots, at about (300, 300).
        assert_eq!(done_on(&pc), ["click 772,430"], "{result}");
    }

    /// An icon without a name, and nothing comes of clicking on it. The AI points in the enlarged
    /// picture, then on the whole screen, and so on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_click_in_vain_is_known_by_its_place_on_the_screen() {
        use crate::made_up::found;
        use crate::servers::How;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, at, _| found(How::Other, "", at.unwrap_or_default())));
        let click = |x: u32, y: u32| json!([{"action": "click", "target": "printer icon", "x": x, "y": y, "effect": "none"}]);
        // The middle of the enlarged picture is the same place.
        let (far, close) = (click(300, 600), click(500, 500));
        let next = [("a", "b", close.clone()), ("b", "c", far.clone()), ("c", "d", close), ("d", "e", far.clone())];
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "InVain", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", far.clone()))],
            _ => {
                let came = answer(msg).and_then(|(id, _)| next.iter().find(|(after, ..)| *after == id));
                came.map(|(_, id, steps)| vec![(600, call(id, steps.clone()))]).unwrap_or_default()
            }
        }).await;
        write(&glide, "print this page for me");
        let (_, result) = when(&log, answered("e")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(result.contains("clicked that 2 times") && done_on(&pc).len() == 2, "{result} {:?}", done_on(&pc));
    }

    /// The thing isn't in the enlarged picture, and the AI does as it was told.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wait_gives_the_whole_screen_back() {
        use crate::made_up::found;
        use crate::servers::How;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, at, _| found(How::Other, "", at.unwrap_or_default())));
        let click = json!([{"action": "click", "x": 300, "y": 600, "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "BackPart", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", clicks_at("gear icon", 800)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(600, call("b", waits(1)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "b") => vec![(600, call("c", click.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "change the colours on this page for me");
        let (_, first) = when(&log, answered("a")).await;
        assert!(first.contains("send one `wait` step"), "{first}");
        when(&log, answered("b")).await;
        // The whole screen, a part of it, and all of it again.
        let pictures = log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
        assert_eq!(pictures, 3, "{:#?}", sent(&log));
        let (_, result) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 768,864"], "{result}");
    }

    /// A digit in a cell, a row that gets a slightly darker shade and a tick in a box. Glide sees
    /// that something has changed, and so must the AI.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_small_change_is_shown_to_the_ai_too() {
        let types = json!([{"action": "type", "text": "5", "effect": "none"}]);
        for (name, steps, place, shade) in [
            ("Digit", types, [600, 600, 14, 20], 0),
            ("MarkedRow", clicks_at("Budget", 500), [0, 650, 2560, 60], 220),
            ("Ticked", clicks_at("Remember me", 500), [1272, 712, 14, 14], 0),
        ] {
            let pc = Desktop::default();
            pc.world().leads_to = Some(Box::new(move |w, _| w.paint(0, place, shade)));
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", steps.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "do that in the list for me please");
            let (_, result) = when(&log, answered("a")).await;
            until(|| log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count() == 2 || result.contains("still shows")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(!result.contains("The last picture still shows how it looks"), "{name}: {result} {:#?}", sent(&log));
        }
    }

    /// The line breaks just after the last word. The new connection hears it again, and has to see
    /// what it's about.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_is_heard_again_comes_with_a_picture() {
        let (glide, _ui, log) = glide_on(Desktop::default(), quietly(true), "Blind", |n, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if n == 0 && sound(msg).is_some() => vec![(1500, json!("1011"))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "klicka på den blå", 1000).await;
        when(&log, |n, msg| (n == 1 && sound(msg).is_some()).then_some(())).await;
        let shown = || log.lock().unwrap().iter().any(|(_, n, msg)| *n == 1 && is_a_picture(msg));
        until(shown).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// The AI gets a closer look and asks which one they mean. They answer in a word, and the whole
    /// screen goes as they begin. If the microphone doesn't notice them, the AI still points in the
    /// enlarged picture.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_who_answers_at_once_doesnt_move_the_click() {
        use crate::servers::Answer;
        const WORD: u64 = 400;
        for (name, loud, place) in [("Which", true, "click 1280,720"), ("Softly", false, "click 2048,720")] {
            let aloud = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAAAAAA"}}]}}});
            let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(|_, _, _| Answer::default()));
            let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).as_deref() == Some("ett") => vec![(900, heard("Klicka på kugghjulet")), (905, call("a", clicks_at("gear icon", 800)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(600, aloud.clone()), (700, says("Vilket av dem?"))],
                _ if sound(msg).as_deref() == Some("två") => vec![
                    (WORD, voice(false)),
                    (WORD + 700, heard("Det till höger")),
                    (WORD + 1300, call("b", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}]))),
                ],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "ett", 700).await;
            when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(1800)).await;
            let began = Instant::now();
            if loud {
                say(&glide, "två", WORD).await;
            } else {
                glide.mic.send(MicEvent::LivePcm16("två".as_bytes().to_vec())).unwrap();
            }
            let (_, result) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let over = began + Duration::from_millis(WORD + 300);
            let in_time = log.lock().unwrap().iter().any(|(at, _, msg)| is_a_picture(msg) && *at > began && *at < over);
            assert_eq!(in_time, loud, "{name}: {:#?}", sent(&log));
            // The middle of the whole screen if it had seen that, or of the enlarged part.
            assert_eq!(done_on(&pc), [place], "{name}: {result} {:#?}", sent(&log));
        }
    }

    /// “Öppna anteckningar och berätta vad klockan är.” The window comes up while the AI talks.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_picture_goes_while_the_ai_talks_also_when_an_app_comes_up() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(3000), notepad));
        pc.world().leads_to = Some(Box::new(move |w, did| if did == "open notepad" {
            w.after(3000, |w| w.paint(0, [100, 100, 1500, 800], 60));
        }));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "TalksOn", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).is_some() => {
                let aloud = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAAAAAA"}}]}}});
                (0..60).map(|n| (1600 + n * 100, aloud.clone())).collect()
            }
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
        say(&glide, "öppna", 1000).await;
        let pictures = || log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
        let before = pictures();
        until(|| pc.active_window() == 300).await;
        tokio::time::sleep(Duration::from_millis(900)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pictures(), before, "{:#?}", sent(&log));
    }

    /// The first picture takes a while, and is from just before something came up on the screen.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_look_that_is_asked_for_during_another_isnt_lost() {
        let pc = Desktop::default();
        pc.world().a_look_takes = Duration::from_millis(900);
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "During", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        glide.cmd_tx.send(AppCommand::Talk(true)).unwrap();
        until(|| pc.world().pictures == 1).await;
        pc.world().paint(0, [100, 100, 1500, 900], 60);
        say(&glide, "vad betyder det", 1500).await;
        until(|| log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count() == 2).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
    }

    /// Google's answer to the ping and the AI's next call are handled at the same moment, on a PC
    /// that was busy with something else when they came.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_busy_pc_doesnt_make_an_answer_old() {
        let pc = Desktop::default();
        let busy = pc.clone();
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "Busy", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg) == Some("hello there") => vec![(600, says("Hi."))],
            _ if words(msg).is_some_and(|w| w.contains("save it")) => {
                let busy = busy.clone();
                std::thread::spawn(move || {
                    let _held = busy.world();
                    std::thread::sleep(Duration::from_millis(1800));
                });
                // It takes a while until the answer to the ping comes.
                std::thread::sleep(Duration::from_millis(300));
                vec![(1000, call("a", clicks_at("Spara", 500)))]
            }
            _ => vec![],
        }).await;
        write(&glide, "hello there");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        write(&glide, "save it for me");
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!result.contains("written something new"), "{result} {:#?}", sent(&log));
    }

    /// “Klicka på kugghjulet.” It has no name, and the AI calls it something new each time. But it goes on pointing at the same
    /// one, first on the screen and then in the enlarged picture. In a live test it never got there.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_icon_is_clicked_whatever_the_ai_calls_it() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        // Near a corner, and in the middle of the enlarged picture.
        for (name, first, closer) in [("SunIcon", (18, 85), (67, 281)), ("SunMiddle", (400, 400), (500, 500))] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(|words, at, exact| match at {
                Some(_) if words == "kugghjul" && !exact => Answer { several: 2, ..Default::default() },
                Some(at) => found(How::Other, "", at),
                None => Answer::default(),
            }));
            let icon = |words: &str, (x, y): (i32, i32)| json!([{"action": "click", "target": words, "x": x, "y": y, "effect": "none"}]);
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(100, call("a", icon("kugghjul", first)))],
                Some(("a", _)) => vec![(100, call("b", icon("solikon", closer)))],
                Some(("b", result)) if result.contains("Didn’t") => vec![(100, call("c", icon("inställningsikon", closer)))],
                Some(("b", _)) => vec![(100, call("c", waits(1)))],
                _ => vec![],
            })
            .await;
            write(&glide, "klicka på kugghjulet åt mig, tack");
            when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let did = done_on(&pc);
            let at: Vec<i32> = did.first().map(|did| did.trim_start_matches("click ").split(',').map(|n| n.parse().unwrap()).collect()).unwrap_or_default();
            let near = |at: i32, of: i32, size: i32| (at - of * size / 1000).abs() <= 10;
            assert!(did.len() == 1 && near(at[0], first.0, 2560) && near(at[1], first.1, 1440), "{name}: {did:?} {:#?}", sent(&log));
        }
    }

    /// The words are on row 1, and the AI points right at the bin on row 5 in an enlarged picture. It hears that this seems to be another
    /// row, and gets a picture of the part between them. There, the same numbers are row 3. Nobody has pointed at that.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_numbers_in_another_picture_are_no_other_row() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        // Rows of 60 pixels, each with a bin without a name at x = 2200.
        pc.world().finds = Some(Box::new(|_, at, _| {
            let Some((x, y)) = at else { return Answer::default() };
            let (row, its) = ((y - 330).div_euclid(60), 420);
            let (middle, mark) = (360 + 60 * row, Some((200, its)));
            match (x - 2200).abs() <= 16 && (y - middle).abs() <= 16 {
                true if row == 1 => Answer { mark, ..found(How::Beside, "", (2200, middle)) },
                true => Answer { mark, near: Some((2200, its)), ..found(How::Other, "", (2200, middle)) },
                false => Answer { mark, ..Answer::default() },
            }
        }));
        let bin = |x: u32, y: u32| json!([{"action": "click", "target": "papperskorg", "beside": "Budget 2027", "x": x, "y": y, "effect": "delete"}]);
        let next = |id: &str| match id {
            "a" => Some("b"),
            "b" => Some("c"),
            "c" => Some("d"),
            _ => None,
        };
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "SameNumbers", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            // A little beside it first.
            _ if words(msg).is_some() => vec![(100, call("a", bin(845, 458)))],
            _ => answer(msg).and_then(|(id, _)| next(id)).map(|id| (100, call(id, bin(548, 500)))).into_iter().collect(),
        })
        .await;
        write(&glide, "släng Budget 2027 åt mig, tack");
        let (_, second) = when(&log, answered("b")).await;
        assert!(second.contains("another row than “Budget 2027”"), "{second}");
        let (_, third) = when(&log, answered("c")).await;
        assert!(done_on(&pc).is_empty() && third.contains("the same as before"), "{:?}: {third}", done_on(&pc));
        // It still means the one that it pointed at.
        let (_, last) = when(&log, answered("d")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 2200,660"], "{last}");
    }

    /// The AI points at the same icon for the third time, now in the enlarged picture. When it
    /// hears that it's no use, it points at the icon beside it, in the same picture.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_place_in_the_enlarged_picture_is_still_one_after_a_click_in_vain() {
        use crate::made_up::found;
        use crate::servers::How;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, at, _| found(How::Other, "", at.unwrap_or_default())));
        let click = |x: u32, y: u32| json!([{"action": "click", "target": "printer icon", "x": x, "y": y, "effect": "none"}]);
        let bare = |x: u32, y: u32| json!([{"action": "click", "x": x, "y": y, "effect": "none"}]);
        let next = [
            ("a", "b", bare(300, 600)),
            ("b", "c", click(330, 600)),
            // 300, 600 on the screen, in a picture of 180..480 and 450..750.
            ("c", "d", bare(400, 500)),
            ("d", "e", bare(800, 500)),
        ];
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "VainClose", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", bare(300, 600)))],
            _ => {
                let came = answer(msg).and_then(|(id, _)| next.iter().find(|(after, ..)| *after == id));
                came.map(|(_, id, steps)| vec![(600, call(id, steps.clone()))]).unwrap_or_default()
            }
        }).await;
        write(&glide, "print this page for me");
        let (_, result) = when(&log, answered("e")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // 180 + 0.3 * 800 = 420 thousandths of 2560.
        assert_eq!(done_on(&pc).last().map(String::as_str), Some("click 1075,864"), "{result} {:?} {:#?}", done_on(&pc), sent(&log));
    }

    /// “Slå på Bluetooth.” It was on already, and the AI turns it off. It hears that, and turns it back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_switch_can_be_turned_back() {
        use crate::made_up::{found, that_is};
        use crate::servers::How;
        let pc = Desktop::default();
        let switch = pc.clone();
        // Each click turns it.
        pc.world().finds = Some(Box::new(move |words, at, _| {
            let clicks = switch.world().did.len();
            that_is(clicks % 2 == 0, found(How::Name, if words.is_empty() { "Bluetooth" } else { words }, at.unwrap_or_default()))
        }));
        pc.world().leads_to = Some(Box::new(|w, _| {
            let shade = if w.did.len() == 1 { 30 } else { 200 };
            w.paint(0, [1284, 715, 11, 11], shade);
        }));
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "TurnBack", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some_and(|words| words.contains("bluetooth")) => vec![(600, call("a", clicks_at("Bluetooth", 500)))],
            _ => {
                let next = answer(msg).and_then(|(id, _)| [("a", "b"), ("b", "c")].into_iter().find(|(after, _)| *after == id));
                next.map(|(_, id)| vec![(600, call(id, clicks_at("Bluetooth", 500)))]).unwrap_or_default()
            }
        }).await;
        write(&glide, "turn on bluetooth for me please");
        let heard = [when(&log, answered("a")).await.1, when(&log, answered("b")).await.1, when(&log, answered("c")).await.1];
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(heard[0].starts_with("Clicked “Bluetooth”. “Bluetooth” is off now"), "{heard:#?}");
        // It may only have asked for the same thing once more, as live models do. Nobody has looked since then.
        assert!(heard[1].contains("Already done") && heard[1].contains("That click turned “Bluetooth” off. If it should be on"), "{heard:#?}");
        assert!(heard[2].starts_with("Clicked “Bluetooth”. “Bluetooth” is on now") && done_on(&pc).len() == 2, "{heard:#?}");
    }

    /// “Skicka” is grey until a box has been ticked. Then another one is, that the app is wrong about, and
    /// the AI asks for it once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_grey_button_is_only_clicked_when_the_ai_insists() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let click = |target: &str| json!([{"action": "click", "target": target, "x": 500, "y": 500, "effect": "none"}]);
        for (name, after_that, does) in [
            ("GreyFirst", vec![("b", click("Jag godkänner")), ("c", click("Skicka"))], vec!["click 1280,720", "click 1280,720"]),
            ("GreyAgain", vec![("b", click("Skicka"))], vec!["click 1280,720"]),
        ] {
            let pc = Desktop::default();
            let ticked = pc.clone();
            pc.world().finds = Some(Box::new(move |words, at, _| {
                let it = found(How::Name, words, at.unwrap_or_default());
                if words == "Skicka" && ticked.world().did.is_empty() { in_grey(it) } else { it }
            }));
            pc.world().leads_to = Some(Box::new(|w, _| w.paint(0, [200, 200, 1500, 900], 60)));
            let last = after_that.last().unwrap().0;
            let mut left = after_that.into_iter();
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some_and(|words| words.contains("send the form")) => vec![(600, call("a", json!([{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "none"}])))],
                _ if answer(msg).is_some() => left.next().map(|(id, steps)| vec![(600, call(id, steps))]).unwrap_or_default(),
                _ => vec![],
            }).await;
            write(&glide, "send the form for me please");
            let (_, first) = when(&log, answered("a")).await;
            let (_, then) = when(&log, answered(last)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(first.contains("greyed out") && then.starts_with("Clicked “Skicka”"), "{name}: {first} … {then}");
            assert_eq!(done_on(&pc), does, "{name}: {:#?}", sent(&log));
        }
    }

    /// An app says all the time that something is grey. The AI waits a moment before it asks for it again, or
    /// it needs a closer look each time at a picture without a name. That holds it back only once.
    #[tokio::test(flavor = "multi_thread")]
    async fn something_grey_is_held_back_only_once() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let click = |x: u32, y: u32| json!({"action": "click", "target": "Skicka", "x": x, "y": y, "effect": "send"});
        for (name, has_name, allow_all) in [("GreyWaits", true, true), ("GreyAsks", true, false), ("GreyPicture", false, true)] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(move |words, at, _| {
                in_grey(if has_name { found(How::Name, words, at.unwrap_or_default()) } else { found(How::Other, "", at.unwrap_or_default()) })
            }));
            const IDS: [&str; 5] = ["a", "b", "c", "d", "e"];
            let mut left = IDS.into_iter();
            let (glide, ui, log) = glide_as_set(pc.clone(), AppConfig { allow_all, ..Default::default() }, name, move |_, msg| {
                let steps = match answer(msg) {
                    _ if msg.get("setup").is_some() => return vec![ready()],
                    None if words(msg).is_none() => return vec![],
                    // It always points right, also in an enlarged picture.
                    Some((_, result)) if result.contains("The last picture is an enlarged part") => json!([click(500, 500)]),
                    Some((_, result)) if result.contains("greyed out") && has_name => json!([{"action": "wait", "seconds": 1, "effect": "none"}, click(800, 250)]),
                    _ => json!([click(800, 250)]),
                };
                left.next().map(|id| vec![(600, call(id, steps))]).unwrap_or_default()
            }).await;
            write(&glide, "send the form for me please");
            let (began, mut asked) = (Instant::now(), 0);
            while began.elapsed() < PATIENCE && !log.lock().unwrap().iter().any(|(_, _, msg)| answer(msg).is_some_and(|(id, _)| id == "e")) {
                for event in ui.try_iter() {
                    if let UiEvent::ApprovalNeeded(question) = event {
                        asked += 1;
                        let _ = question.reply.send(true);
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(!done_on(&pc).is_empty() && asked <= 2, "{name}: they said yes {asked} times, {:?} {:#?}", done_on(&pc), sent(&log));
        }
    }

    /// “Ta bort räkningen från Lund.” That is on every row, so the AI gets an enlarged picture. The one that it
    /// points at there is grey. Then it sends the very same numbers again, as it was told to.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_click_again_goes_to_the_same_place() {
        use crate::made_up::{found, in_grey};
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        // The rows further up are grey, and the one in the middle of the screen isn't.
        pc.world().finds = Some(Box::new(|words, at, exact| match at.unwrap_or_default() {
            (_, y) if y < 600 && !exact => Answer { several: 3, ..Default::default() },
            at if at.1 < 600 => in_grey(found(How::Name, words, at)),
            at => found(How::Name, words, at),
        }));
        let click = |x: u32, y: u32| json!([{"action": "click", "target": "Ta bort", "x": x, "y": y, "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "GreyCloser", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click(800, 250)))],
            Some(("a", _)) => vec![(600, call("b", click(520, 510)))],
            Some(("b", _)) => vec![(600, call("c", click(520, 510)))],
            _ => vec![],
        }).await;
        write(&glide, "remove the bill from Lund for me");
        let (_, second) = when(&log, answered("b")).await;
        let (_, third) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(second.contains("greyed out"), "{second}");
        // (520, 510) on the whole screen is another row.
        assert_eq!(done_on(&pc), ["click 2063,364"], "{third}");
    }

    /// “Skicka” is grey. What the AI asks for after that is another button that is grey, too, or a place without
    /// words where something else has come up since. Neither of them is what it was told about.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_click_after_something_grey_is_like_any_other() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let other = json!([{"action": "click", "target": "Publicera", "x": 700, "y": 500, "effect": "send"}]);
        let bare = json!([{"action": "click", "x": 700, "y": 500, "effect": "none"}]);
        for (name, allow_all, then, hears) in [
            ("GreyOther", true, &other, "“Publicera” yet: it’s greyed out"),
            ("GreyOtherAsks", false, &other, "“Publicera” yet: it’s greyed out"),
            ("GreyBare", true, &bare, "the screen has changed there"),
        ] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(|words, at, _| in_grey(found(How::Name, words, at.unwrap_or_default()))));
            let (screen, then) = (pc.clone(), then.clone());
            let (glide, ui, log) = glide_as_set(pc.clone(), AppConfig { allow_all, ..Default::default() }, name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", clicks_at("Skicka", 300)))],
                Some(("a", _)) => {
                    if name == "GreyBare" {
                        screen.world().after(300, |w| w.paint(0, [1500, 500, 700, 500], 40));
                    }
                    vec![(900, call("b", then.clone()))]
                }
                _ => vec![],
            }).await;
            write(&glide, "send the form for me please");
            let (_, second) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let asked = ui.try_iter().filter(|event| matches!(event, UiEvent::ApprovalNeeded(_))).count();
            assert!(done_on(&pc).is_empty() && asked == 0 && second.contains(hears), "{name}: asked {asked}, {:?} {second}", done_on(&pc));
        }
    }

    /// The AI asks for something more before it knows that “Skicka” is grey, or that it can't be found any more. That was
    /// planned for a form that has been sent, and no enlarged picture has gone to it.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_asked_for_before_a_click_was_held_back_isnt_done() {
        use crate::made_up::{found, in_grey};
        use crate::servers::{Answer, How};
        let types = json!([{"action": "type", "text": "Hej", "effect": "none"}, {"action": "press", "text": "enter", "effect": "none"}]);
        let waits = json!([{"action": "wait", "target": "Klart", "seconds": 20, "effect": "none"}]);
        for (name, is_grey, second) in [
            ("GreyTwo", true, clicks_at("Stäng", 700)),
            ("GreyTwice", true, clicks_at("Skicka", 503)),
            ("GreyWrites", true, types.clone()),
            ("GreyWaitsOn", true, waits),
            ("GoneTwo", false, clicks_at("Stäng", 700)),
            ("GoneWrites", false, types.clone()),
        ] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(move |words, at, _| match words {
                "Skicka" if is_grey => in_grey(found(How::Name, words, at.unwrap_or_default())),
                "Skicka" => Answer { too_slow: true, ..Default::default() },
                _ => found(How::Name, words, at.unwrap_or_default()),
            }));
            let screen = pc.clone();
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => {
                    if !is_grey {
                        screen.world().after(300, |w| w.paint(0, [500, 500, 1500, 500], 40));
                    }
                    vec![(600, call("a", clicks_at("Skicka", 500))), (610, call("b", second.clone()))]
                }
                _ => vec![],
            }).await;
            write(&glide, "send the form and close it");
            let (_, first) = when(&log, answered("a")).await;
            let (_, second) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(done_on(&pc).is_empty() && !first.contains("enlarged") && !second.contains("enlarged"), "{name}: {:?} {first} … {second}", done_on(&pc));
            assert!(second.contains("the click before it wasn’t done"), "{name}: {second}");
            assert!(second.contains("before you could know"), "{name}: {second}");
        }
    }

    /// “Vänta tills filen är klar och skicka den.” The AI asks for both at once, in a call each. The file never gets there, or it
    /// says “Klar om 3 minuter”. Nothing is sent before the AI knows that.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_asked_for_before_a_wait_was_in_vain_isnt_done() {
        use crate::made_up::found;
        use crate::servers::{Answer, How};
        for (name, comes) in [("NeverUp", false), ("SoonUp", true)] {
            let pc = Desktop::default();
            let since = Instant::now();
            pc.world().finds = Some(Box::new(move |words, at, _| match at {
                Some(at) => found(How::Name, words, at),
                None if comes && since.elapsed() > Duration::from_millis(1500) => found(How::Like, "Klar om 3 minuter", (700, 480)),
                None => Answer::default(),
            }));
            let waits = json!([{"action": "wait", "target": "Klar", "seconds": 2, "effect": "none"}]);
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", waits.clone())), (610, call("b", clicks_at("Skicka", 500)))],
                _ => vec![],
            }).await;
            write(&glide, "wait for the file and send it");
            let (_, second) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(done_on(&pc).is_empty() && second.contains("before you could know"), "{name}: {:?} {second}", done_on(&pc));
        }
    }

    /// Many forms only look at a box when it's left, and then wake the button. A click on the button leaves the
    /// box, too, although it does nothing else. The AI hears about that, and may just send the click again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_form_that_looks_at_a_box_when_it_is_left_can_be_sent() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let pc = Desktop::default();
        // Whether the button is awake, and whether the form is sent.
        let state = Arc::new(std::sync::Mutex::new((false, false)));
        let (looks, turns) = (state.clone(), state.clone());
        pc.world().finds = Some(Box::new(move |words, at, _| {
            let it = found(How::Name, words, at.unwrap_or_default());
            if words == "Skicka" && !looks.lock().unwrap().0 { in_grey(it) } else { it }
        }));
        pc.world().leads_to = Some(Box::new(move |w, did| if did == "click 1280,1008" {
            let mut state = turns.lock().unwrap();
            let shade = if state.0 { 60 } else { 90 };
            *state = (true, state.0);
            w.paint(0, if state.1 { [200, 200, 1800, 900] } else { [1240, 996, 80, 24] }, shade);
            // A green tick comes up beside the box that was left.
            w.paint(0, [1700, 420, 24, 24], 120);
        }));
        let send = json!({"action": "click", "target": "Skicka", "x": 500, "y": 700, "effect": "send"});
        let first = json!([{"action": "click", "target": "Namn", "x": 500, "y": 300, "effect": "none"}, {"action": "type", "text": "Anna", "effect": "none"}, send]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "GreyLeft", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", first.clone()))],
            Some(("a", _)) => vec![(600, call("b", json!([send])))],
            Some(("b", _)) => vec![(600, call("c", json!([send])))],
            Some(("c", _)) => vec![(600, call("d", json!([send])))],
            _ => vec![],
        }).await;
        write(&glide, "my name is Anna, fill it in and send the form");
        let (_, first) = when(&log, answered("a")).await;
        let (_, third) = when(&log, answered("c")).await;
        when(&log, answered("d")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(first.contains("press `tab`") && third.contains("shown in grey when you clicked"), "{first} … {third}");
        assert!(state.lock().unwrap().1, "it isn’t sent: {:?} {:#?}", done_on(&pc), sent(&log));
    }

    /// “Betala” is grey the first time. The AI asks once more, as it was told to, and the page wakes the button just
    /// before the click. Or the app says all the time that it's grey, and is wrong. Live models then like to ask
    /// for the same thing again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_bill_isnt_paid_twice_because_the_button_was_grey() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        for (name, wakes) in [("PayWakes", true), ("PayWrong", false)] {
            let pc = Desktop::default();
            let told = Arc::new(AtomicBool::new(false));
            let (knows, mut asked) = (told.clone(), None::<Instant>);
            pc.world().finds = Some(Box::new(move |words, at, _| {
                let is_awake = wakes && knows.load(Ordering::SeqCst) && asked.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(100);
                let it = found(How::Name, words, at.unwrap_or_default());
                if is_awake { it } else { in_grey(it) }
            }));
            // Something goes round in the button while the bank thinks.
            pc.world().leads_to = Some(Box::new(|w, _| w.paint(0, [1250, 708, 60, 24], 90)));
            let pay = |x: u32| json!([{"action": "click", "target": "Betala", "x": x, "y": 500, "effect": "pay"}]);
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", pay(500)))],
                Some(("a", _)) => {
                    told.store(true, Ordering::SeqCst);
                    vec![(700, call("b", pay(500))), (800, call("c", pay(501)))]
                }
                // An AI that is told to send it again does.
                Some(("c", result)) if result.contains("send the click again") => vec![(700, call("d", pay(500)))],
                Some(("c", _)) => vec![(700, call("d", waits(1)))],
                _ => vec![],
            }).await;
            write(&glide, "pay the bill for me please");
            when(&log, answered("d")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), 1, "{name}: {:?} {:#?}", done_on(&pc), sent(&log));
        }
    }

    /// A box is grey until someone clicks in it. The AI asks once more for the click and the text, and then for the
    /// very same again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_name_is_written_only_once_in_a_box_that_was_grey() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let pc = Desktop::default();
        let screen = pc.clone();
        pc.world().finds = Some(Box::new(move |words, at, _| {
            let it = found(How::Name, words, at.unwrap_or_default());
            if screen.world().did.is_empty() { in_grey(it) } else { it }
        }));
        let fill_in = |x: u32| json!([{"action": "click", "target": "Namn", "x": x, "y": 500, "effect": "none"}, {"action": "type", "text": "Anna", "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "NameTwice", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", fill_in(500)))],
            Some(("a", _)) => vec![(700, call("b", fill_in(500))), (800, call("c", fill_in(501)))],
            _ => vec![],
        }).await;
        write(&glide, "my name is Anna, fill it in for me");
        when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 1280,720", "type Anna"], "{:#?}", sent(&log));
    }

    /// “Skicka” is grey for a moment. The AI waits for it and clicks, as it was told to, and asks for the click once
    /// more right after that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_mail_isnt_sent_twice_because_of_a_wait_before_it() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let pc = Desktop::default();
        let mut since: Option<Instant> = None;
        pc.world().finds = Some(Box::new(move |words, at, _| {
            let it = found(How::Name, words, at.unwrap_or((1280, 720)));
            if since.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(1800) { in_grey(it) } else { it }
        }));
        pc.world().leads_to = Some(Box::new(|w, _| w.paint(0, [1250, 708, 60, 24], 90)));
        let send = |x: u32| json!({"action": "click", "target": "Skicka", "x": x, "y": 500, "effect": "send"});
        let wait = json!({"action": "wait", "target": "Skicka", "seconds": 5, "effect": "none"});
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "WaitSend", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", json!([send(500)])))],
            Some(("a", _)) => vec![(700, call("b", json!([wait, send(500)]))), (900, call("c", json!([send(501)])))],
            _ => vec![],
        }).await;
        write(&glide, "send the mail for me please");
        when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 1280,720"], "{:#?}", sent(&log));
    }

    /// “Jag godkänner” is ticked, and the server needs a while to wake “Skicka”. The AI hears that, and asks for both steps
    /// once more.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_box_stays_ticked_when_both_steps_are_asked_for_again() {
        use crate::made_up::{found, in_grey, that_is};
        use crate::servers::How;
        let pc = Desktop::default();
        // Whether it's ticked, and since when.
        let state = Arc::new(std::sync::Mutex::new((false, Instant::now())));
        let (looks, turns) = (state.clone(), state.clone());
        pc.world().finds = Some(Box::new(move |words, at, _| {
            let (is_ticked, since) = *looks.lock().unwrap();
            let it = found(How::Name, words, at.unwrap_or_default());
            match words {
                "Skicka" if is_ticked && since.elapsed() > Duration::from_millis(2600) => it,
                "Skicka" => in_grey(it),
                _ => that_is(is_ticked, found(How::Name, "Jag godkänner", at.unwrap_or_default())),
            }
        }));
        pc.world().leads_to = Some(Box::new(move |w, did| if did == "click 1280,432" {
            let mut state = turns.lock().unwrap();
            *state = (!state.0, Instant::now());
            w.paint(0, [1274, 426, 12, 12], if state.0 { 20 } else { 235 });
        }));
        let send = json!({"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"});
        let both = json!([{"action": "click", "target": "Jag godkänner", "x": 500, "y": 300, "effect": "agree"}, send]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "TickAgain", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", both.clone()))],
            Some(("a", _)) => vec![(700, call("b", both.clone()))],
            Some(("b", result)) if result.contains("send only the rest") => vec![(700, call("c", json!([send])))],
            Some(("b", _)) => vec![(700, call("c", both.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "I agree to that, send the form for me");
        when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc), ["click 1280,432", "click 1280,720"], "{:#?}", sent(&log));
        assert!(state.lock().unwrap().0);
    }

    /// An app says all the time that something is grey, and is wrong. The AI does just what it was told to do about it:
    /// it leaves the box with Tab, or waits for the words on the button, and sends the click again.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ai_that_does_what_the_words_say_gets_on() {
        use crate::made_up::{found, in_grey};
        use crate::servers::How;
        let click = json!({"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"});
        let tab = json!({"action": "press", "text": "tab", "effect": "none"});
        let wait = json!({"action": "wait", "target": "Skicka", "seconds": 1, "effect": "none"});
        for (name, first, allow_all) in [("GreyTab", &tab, true), ("GreyWords", &wait, true), ("GreyTabAsks", &tab, false)] {
            let pc = Desktop::default();
            pc.world().finds = Some(Box::new(|words, at, _| in_grey(found(How::Name, words, at.unwrap_or_default()))));
            let mut left = ["a", "b", "c", "d"].into_iter();
            let (alone, both) = (json!([click]), json!([first, click]));
            let (glide, ui, log) = glide_as_set(pc.clone(), AppConfig { allow_all, ..Default::default() }, name, move |_, msg| {
                let steps = match answer(msg) {
                    _ if msg.get("setup").is_some() => return vec![ready()],
                    None if words(msg).is_none() => return vec![],
                    Some((_, result)) if !result.contains("grey") => return vec![],
                    Some(_) => &both,
                    None => &alone,
                };
                left.next().map(|id| vec![(600, call(id, steps.clone()))]).unwrap_or_default()
            }).await;
            write(&glide, "send the form for me please");
            let began = Instant::now();
            let clicked = |pc: &Desktop| done_on(pc).iter().any(|did| did.starts_with("click"));
            while began.elapsed() < PATIENCE && !clicked(&pc) && !log.lock().unwrap().iter().any(|(_, _, msg)| answer(msg).is_some_and(|(id, _)| id == "d")) {
                for event in ui.try_iter() {
                    if let UiEvent::ApprovalNeeded(question) = event {
                        let _ = question.reply.send(true);
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(clicked(&pc), "{name}: {:?} {:#?}", done_on(&pc), sent(&log));
        }
    }

    /// “Ta bort” on a row far up is grey, and the AI pointed at it in the middle of an enlarged picture. Then it wants
    /// “Avbryt”, in the middle of the whole screen, which it has got again.
    #[tokio::test(flavor = "multi_thread")]
    async fn another_thing_with_the_same_numbers_is_where_it_is() {
        use crate::made_up::{found, in_grey};
        use crate::servers::{Answer, How};
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|words, at, exact| {
            let (x, y) = at.unwrap_or_default();
            let reach = if exact { 77 } else { 384 };
            match words {
                "Avbryt" if (x - 1280).abs() <= reach && (y - 720).abs() <= reach / 2 => found(How::Name, words, (1280, 720)),
                "Avbryt" => found(How::Other, "Ta bort", (x, y)),
                _ if !exact => Answer { several: 3, ..Default::default() },
                _ => in_grey(found(How::Name, words, (x, y))),
            }
        }));
        let click = |target: &str, x: u32, y: u32| json!([{"action": "click", "target": target, "x": x, "y": y, "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "SameNumbers", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", click("Ta bort", 800, 250)))],
            Some(("a", _)) => vec![(600, call("b", click("Ta bort", 500, 500)))],
            Some(("b", _)) => vec![(600, call("c", click("Avbryt", 500, 500)))],
            _ => vec![],
        }).await;
        write(&glide, "remove the bill from Lund, or cancel if you can’t");
        let (_, second) = when(&log, answered("b")).await;
        let (_, third) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(second.contains("greyed out"), "{second}");
        assert_eq!(done_on(&pc), ["click 1280,720"], "{third}");
    }

    /// The AI asks for a click in a box, and for the text in the next call. The same words are on several things, so it
    /// gets an enlarged picture, and the text would end up where someone wrote before.
    #[tokio::test(flavor = "multi_thread")]
    async fn text_waits_when_the_click_before_it_needs_a_closer_look() {
        use crate::servers::Answer;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| Answer { several: 3, ..Default::default() }));
        let types = json!([{"action": "type", "text": "Faktura 1451", "effect": "none"}, {"action": "press", "text": "enter", "effect": "none"}]);
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "TextToo", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", clicks_at("Ämne", 500))), (610, call("b", types.clone()))],
            _ => vec![],
        }).await;
        write(&glide, "write the number of the bill in the subject");
        let (_, first) = when(&log, answered("a")).await;
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(first.contains("an enlarged part of the screen"), "{first}");
        assert!(done_on(&pc).is_empty() && second.contains("the click before it wasn’t done"), "{:?} … {second}", done_on(&pc));
    }

    /// The person says no to a click. What the AI asked for in the same breath was for when it's done.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_comes_after_a_click_that_they_said_no_to_isnt_done() {
        let pc = Desktop::default();
        let mut begun = false;
        let both = json!({"toolCall": {"functionCalls": [
            {"id": "a", "name": "desktop", "args": {"steps": [{"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"}]}},
            {"id": "b", "name": "desktop", "args": {"steps": clicks_at("Stäng", 900)}},
        ]}});
        let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), "NoTwo", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Skicka mejlet och stäng det", 500);
                plays.push((2200, both.clone()));
                plays
            }
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        let question = asked(&ui).await;
        let _ = question.reply.send(false);
        let (_, second) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty() && second.contains("before you could know"), "{:?} {second}", done_on(&pc));
    }

    /// “Ta bort” is on every row, and the AI has got an enlarged picture. It waits a moment before it clicks in that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wait_before_the_click_doesnt_move_it_to_another_row() {
        use crate::made_up::{found, in_grey};
        use crate::servers::{Answer, How};
        let click = |x: u32, y: u32| json!({"action": "click", "target": "Ta bort", "x": x, "y": y, "effect": "none"});
        let wait = json!({"action": "wait", "target": "Ta bort", "seconds": 1, "effect": "none"});
        for (name, is_grey) in [("WaitCloser", false), ("WaitCloserGrey", true)] {
            let pc = Desktop::default();
            let awake = Arc::new(AtomicBool::new(!is_grey));
            let is_awake = awake.clone();
            // The rows further up are close together. The one in the middle of the screen is another bill.
            pc.world().finds = Some(Box::new(move |words, at, exact| match at {
                None => Answer { several: 4, ..Default::default() },
                Some((_, y)) if y < 600 && !exact => Answer { several: 3, ..Default::default() },
                Some(at) if at.1 < 600 && !is_awake.load(Ordering::SeqCst) => in_grey(found(How::Name, words, at)),
                Some(at) => found(How::Name, words, at),
            }));
            let both = json!([wait, click(520, 510)]);
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(600, call("a", json!([click(800, 250)])))],
                Some(("a", _)) if is_grey => vec![(600, call("b", json!([click(520, 510)])))],
                Some(("a", _)) => vec![(600, call("c", both.clone()))],
                Some(("b", _)) => {
                    awake.store(true, Ordering::SeqCst);
                    vec![(600, call("c", both.clone()))]
                }
                _ => vec![],
            }).await;
            write(&glide, "remove the bill from Lund for me");
            let (_, last) = when(&log, answered("c")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc), ["click 2063,364"], "{name}: {last}");
        }
    }

    /// The AI asks for a click and for a wait in one go. What the click brings up at once only says that it's on
    /// its way, and the report comes after three seconds.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wait_that_comes_with_the_click_waits_for_more_than_what_it_did() {
        let pc = Desktop::default();
        let up = Arc::new(AtomicBool::new(false));
        let there = up.clone();
        pc.world().leads_to = Some(Box::new(move |w, _| {
            let up = up.clone();
            w.paint(0, [900, 500, 600, 200], 120);
            w.after(3000, move |w| {
                w.paint(0, [600, 300, 1400, 800], 30);
                up.store(true, Ordering::SeqCst);
            });
        }));
        let both = json!({"toolCall": {"functionCalls": [
            {"id": "a", "name": "desktop", "args": {"steps": clicks_at("Exportera", 500)}},
            {"id": "b", "name": "desktop", "args": {"steps": [{"action": "wait", "seconds": 8, "effect": "none"}]}},
        ]}});
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "BothWait", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some_and(|words| words.contains("export")) => vec![(600, both.clone())],
            _ => vec![],
        }).await;
        write(&glide, "export the report for me please");
        let (_, second) = when(&log, answered("b")).await;
        let is_up = there.load(Ordering::SeqCst);
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(is_up, "{second} {:#?}", sent(&log));
    }

    /// “Kopiera fakturanumret till mejlet.” The first click marks nothing. The AI marks it once more, and may
    /// have asked for the paste already. What was in the clipboard before is never pasted.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_wasnt_copied_is_marked_again_and_not_pasted() {
        let press = |keys: &str| json!({"action": "press", "text": keys, "effect": "none"});
        let mark = json!({"action": "double_click", "target": "1451", "x": 500, "y": 500, "effect": "none"});
        let menu = json!({"action": "click", "target": "Klistra in", "x": 300, "y": 300, "effect": "none"});
        for (name, too_soon, paste) in [
            ("CopyOnceMore", false, press("ctrl+v")),
            ("PasteTooSoon", true, press("ctrl+v")),
            ("PasteMenu", true, menu),
            ("PasteSpecial", true, press("ctrl+alt+v")),
            ("PasteLink", true, press("ctrl+v")),
        ] {
            let pc = Desktop::default();
            pc.world().copying = None;
            let pasted = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (notes, mut clicks) = (pasted.clone(), 0);
            pc.world().leads_to = Some(Box::new(move |w, did| {
                if did.starts_with("double click") {
                    clicks += 1;
                    w.copying = (clicks == 2).then_some(20);
                }
                if did.starts_with("press ctrl+v") {
                    notes.lock().unwrap().push(w.copies);
                }
            }));
            let all = json!([mark, press("ctrl+c"), press("alt+tab"), paste]);
            let (mut first, rest) = (json!([mark, press("ctrl+c")]), json!([press("alt+tab"), paste]));
            if name == "PasteLink" {
                // The site never makes one.
                first = json!([press("end"), {"action": "click", "target": "Kopiera länk", "x": 500, "y": 500, "effect": "none"}]);
            }
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some_and(|words| words.contains("invoice")) && too_soon => vec![(600, call("a", first.clone())), (700, call("b", rest.clone()))],
                _ if words(msg).is_some_and(|words| words.contains("invoice")) => vec![(600, call("a", all.clone()))],
                Some(("a", _)) if !too_soon => vec![(900, call("b", all.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "copy the invoice number to the mail for me please");
            let (_, first) = when(&log, answered("a")).await;
            let (_, then) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let is = if too_soon { vec![] } else { vec![2] };
            assert_eq!(*pasted.lock().unwrap(), is, "{name}: {:?} {first} … {then}", done_on(&pc));
            assert!(!too_soon || (done_on(&pc).len() == 2 && then.contains("nothing was copied")), "{name}: {:?} {then}", done_on(&pc));
        }
    }

    /// “Kopiera koden.” It is copied, and nothing shows on the page. The AI asks for the same click over and over.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_that_worked_isnt_in_vain() {
        let pc = Desktop::default();
        pc.world().leads_to = Some(Box::new(|w, did| if did.starts_with("click") { w.after(100, |w| w.copies += 1) }));
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "CopyVain", move |_, msg| match answer(msg) {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", clicks_at("Kopiera", 500)))],
            Some(("a", _)) => vec![(900, call("b", clicks_at("Kopiera", 500)))],
            Some(("b", _)) => vec![(900, call("c", clicks_at("Kopiera", 500)))],
            _ => vec![],
        }).await;
        write(&glide, "copy the code for me please");
        let (_, last) = when(&log, answered("c")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(!last.contains("nothing happens") && !sent(&log).iter().any(|sent| sent.contains("othing on the screen changed")), "{:#?}", sent(&log));
        assert_eq!(done_on(&pc), ["click 1280,720"]);
    }

    /// “Gå till nästa sida och kopiera allt.” Nothing is marked there, so nothing is copied. The AI asks for all of it once
    /// more, before it has read that or after.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_isnt_turned_twice_because_nothing_was_copied() {
        let press = |keys: &str| json!({"action": "press", "text": keys, "effect": "none"});
        let next = |x: u32| json!({"action": "click", "target": "Nästa", "x": x, "y": 500, "effect": "none"});
        let mark = json!({"action": "double_click", "target": "1451", "x": 300, "y": 300, "effect": "none"});
        let before = |x: u32| json!([next(x), press("ctrl+a"), press("ctrl+c")]);
        let after = |x: u32| json!([mark, press("ctrl+c"), next(x)]);
        for (name, steps, later) in [
            ("NextCopy", [before(500), before(501)], 100),
            ("NextCopyRead", [before(500), before(501)], 5000),
            ("CopyNext", [after(500), after(501)], 100),
            ("CopyNextRead", [after(500), after(501)], 5000),
        ] {
            let pc = Desktop::default();
            pc.world().copying = None;
            let [first, again] = steps;
            let is_read = later > 1000;
            let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), name, move |_, msg| match answer(msg) {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some_and(|words| words.contains("next page")) => {
                    let mut plays = vec![(600, call("a", first.clone()))];
                    plays.extend((!is_read).then(|| (700, call("b", again.clone()))));
                    plays
                }
                Some(("a", _)) if is_read => vec![(700, call("b", again.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "go to the next page and copy all of it");
            let (_, then) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let turned = done_on(&pc).iter().filter(|did| did.starts_with("click")).count();
            assert!(turned == 1 && then.contains("nothing was copied"), "{name}: {:?} {then}", done_on(&pc));
        }
    }

    /// The enlarged picture takes a while to send, and meanwhile someone else in the room says
    /// something. All of the screen goes after it, when the AI has already begun to look closely.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_picture_that_leaves_after_the_enlarged_one_isnt_seen_with_it() {
        use crate::servers::Answer;
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| Answer::default()));
        let (mut pictures, on_its_way) = (0, Arc::new(AtomicBool::new(false)));
        let sends = on_its_way.clone();
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "SlowLine", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("ett") => vec![
                (100, voice(true)),
                (800, voice(false)),
                (1500, heard("Klicka på kugghjulet")),
                (1505, call("a", clicks_at("gear icon", 800))),
                (1510, turn_over()),
            ],
            _ if is_a_picture(msg) && words(msg).is_none() => {
                pictures += 1;
                // The first one is all of the screen, and this is the enlarged part of it.
                if pictures == 2 {
                    sends.store(true, Ordering::SeqCst);
                    tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(1500)));
                }
                vec![]
            }
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1500, call("b", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}])))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "ett", 700).await;
        until(|| on_its_way.load(Ordering::SeqCst)).await;
        // The AI looks closely, and Google never hears this as a voice.
        say(&glide, "prat", 1000).await;
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // The middle of the enlarged part.
        assert_eq!(done_on(&pc), ["click 2048,720"], "{result} {:#?}", sent(&log));
    }

    /// “Öppna anteckningar och klicka på kugghjulet.” It was opened early. While the AI looks
    /// closely, someone else in the room says something, so all of the screen goes. The AI only
    /// sees that in its next turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_noise_doesnt_move_a_click_in_what_was_opened_early() {
        use crate::made_up::Window;
        use crate::servers::Answer;
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(300), notepad));
        pc.world().leads_to = Some(Box::new(move |w, did| if did == "open notepad" {
            w.after(300, |w| w.paint(0, [100, 100, 1500, 800], 60));
        }));
        pc.world().finds = Some(Box::new(|_, _, _| Answer::default()));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "EarlyNoise", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("öppna") => vec![
                (100, voice(true)),
                (1200, voice(false)),
                (1900, heard("Öppna anteckningar och klicka på kugghjulet")),
                (2400, call("a", clicks_at("gear icon", 800))),
                (2405, turn_over()),
            ],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(2200, call("b", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}])))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och klicka".into())).unwrap();
        say(&glide, "öppna", 1200).await;
        when(&log, answered("a")).await;
        // Google never hears this as a voice.
        say(&glide, "prat", 1000).await;
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // The middle of the enlarged part.
        assert_eq!(done_on(&pc), ["open notepad", "click 2048,720"], "{result} {:#?}", sent(&log));
    }

    /// The AI gets a closer look and asks which one they mean. They say “höger”, and the microphone
    /// notices 0.4 seconds later that they have stopped. When Google has put it into words, the AI
    /// has already begun.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_single_word_doesnt_move_the_click() {
        use crate::servers::Answer;
        const WORD: u64 = 250;
        const PAUSE: u64 = 400;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| Answer::default()));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "OneWord", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("ett") => vec![(900, heard("Klicka på kugghjulet")), (905, call("a", clicks_at("gear icon", 800)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(700, says("Vilket av dem?"))],
            _ if sound(msg).as_deref() == Some("höger") => vec![
                (WORD + 700, heard("Höger")),
                (WORD + 1500, call("b", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}]))),
            ],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "ett", 700).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        say(&glide, "höger", WORD + PAUSE).await;
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // The middle of the enlarged part.
        assert_eq!(done_on(&pc), ["click 2048,720"], "{result} {:#?}", sent(&log));
    }

    /// The AI has had a closer look and asked which one they mean. It answers half a second after
    /// they have said it, and a moment later Google sends the words.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_picture_goes_while_the_ai_answers_about_the_enlarged_one() {
        use crate::servers::Answer;
        let aloud = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": "AAAAAAAA"}}]}}});
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| Answer::default()));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "CutsOff", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("ett") => vec![(900, heard("Klicka på kugghjulet")), (905, call("a", clicks_at("gear icon", 800)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(700, says("Vilket av dem?"))],
            _ if sound(msg).as_deref() == Some("höger") => {
                let mut plays: Vec<_> = (0..30).map(|n| (400 + 450 + n * 100, aloud.clone())).collect();
                plays.push((400 + 700, heard("Den till höger")));
                plays
            }
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "ett", 700).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(1800)).await;
        let began = Instant::now();
        say(&glide, "höger", 400).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let while_it_talks = log.lock().unwrap().iter().filter(|(at, _, msg)| is_a_picture(msg) && *at > began + Duration::from_millis(860)).count();
        assert_eq!(while_it_talks, 0, "{:#?}", sent(&log));
    }

    /// Someone wrote, and the AI looks closely. They turn on the microphone meanwhile, to say
    /// something more, and all of the screen is shown for that.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_microphone_doesnt_move_a_click_in_the_enlarged_picture() {
        use crate::servers::Answer;
        let pc = Desktop::default();
        pc.world().finds = Some(Box::new(|_, _, _| Answer::default()));
        let (glide, _ui, log) = glide_on(pc.clone(), quietly(true), "MicOn", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some() => vec![(600, call("a", clicks_at("gear icon", 800)))],
            _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(1500, call("b", json!([{"action": "click", "x": 500, "y": 500, "effect": "none"}])))],
            _ => vec![],
        }).await;
        write(&glide, "change the colours on this page for me");
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
        let (_, result) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        // The middle of the enlarged part.
        assert_eq!(done_on(&pc), ["click 2048,720"], "{result} {:#?}", sent(&log));
    }

    /// The AI points at a picture in the lower right corner, and it has changed since the AI saw
    /// it. The AI hears that it should look at the new one, so it has to get it. If it doesn't, it
    /// clicks there once more, on something that it has never seen.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ai_that_is_told_to_look_at_the_new_picture_gets_it() {
        // Also when Glide looks everything up first, and one of the screens where nothing happens is seen.
        for (name, cfg, seen_first) in [("Corner", quietly(true), 1), ("CornerAsk", quietly(false), 1), ("CornerAll", sees_all(false), 2)] {
            let pc = Desktop::default();
            let click = json!([on_screen(1, json!({"action": "click", "x": 918, "y": 958, "effect": "none"}))]);
            let (glide, _ui, log) = glide_as_set(pc.clone(), cfg, name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(900, call("a", click.clone()))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(900, call("b", click.clone()))],
                _ => vec![],
            }).await;
            write(&glide, "open the one in the corner for me");
            when(&log, |_, msg| words(msg).map(drop)).await;
            pc.world().paint(0, [2250, 1350, 200, 60], 60);
            let (_, first) = when(&log, answered("a")).await;
            let (_, second) = when(&log, answered("b")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(first.contains("Look at the new one"), "{name}: {first}");
            let pictures = log.lock().unwrap().iter().filter(|(_, _, msg)| is_a_picture(msg)).count();
            assert_eq!(pictures, seen_first + 1, "{name}: {first} {second} {:?} {:#?}", done_on(&pc), sent(&log));
        }
    }

    /// They change their mind just as the AI asks for a click for the old words. That comes right
    /// after Google has got the new ones, on a PC that was busy with something else then.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_busy_pc_doesnt_make_an_old_call_new() {
        let pc = Desktop::default();
        let busy = pc.clone();
        let (glide, _ui, log) = glide_on(pc.clone(), AppConfig::default(), "BusyOld", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if words(msg).is_some_and(|w| w.contains("the second")) => {
                let busy = busy.clone();
                std::thread::spawn(move || {
                    let _held = busy.world();
                    std::thread::sleep(Duration::from_millis(1800));
                });
                // It takes a while until the answer to the ping comes.
                tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(500)));
                vec![(60, call("a", clicks_at("The first mail", 500)))]
            }
            _ => vec![],
        }).await;
        write(&glide, "open the first mail for me");
        when(&log, |_, msg| words(msg).map(drop)).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        write(&glide, "no, I meant the second mail");
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(done_on(&pc).is_empty() && result.contains("written something new"), "{:?} {result} {:#?}", done_on(&pc), sent(&log));
    }

    /// They say yes and press Allow at the same time, and the word comes while Glide writes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_yes_aloud_ends_nothing_that_was_just_allowed() {
        let pc = Desktop::default();
        let mut begun = false;
        let letter = "Hej Anna! Vi ses på fredag. ".repeat(30);
        let written = letter.clone();
        let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), "BothOff", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if is_a_picture(msg) && !std::mem::replace(&mut begun, true) => {
                let mut plays = someone_says("Skriv till Anna och skicka", 500);
                plays.push((2300, call("a", json!([
                    {"action": "type", "text": letter, "effect": "none"},
                    {"action": "click", "target": "Skicka", "x": 500, "y": 500, "effect": "send"},
                ]))));
                plays.extend(someone_says("Ja", 4000));
                plays
            }
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        let question = std::cell::RefCell::new(None);
        until(|| {
            question.borrow_mut().get_or_insert_with(|| ui.try_iter().find_map(|event| match event {
                UiEvent::ApprovalNeeded(question) => Some(question),
                _ => None,
            })).is_some() || { question.borrow_mut().take(); false }
        }).await;
        // The button, half a second after they began to say it.
        tokio::time::sleep(Duration::from_millis(2100)).await;
        question.into_inner().flatten().unwrap().reply.send(true).unwrap();
        let (_, result) = when(&log, answered("a")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(pc.world().typed.get(&100), Some(&written), "{result}");
        assert!(done_on(&pc).last().is_some_and(|did| did.starts_with("click")), "{result}");
    }

    // ------------------------------------------------------------ turning off the microphone

    fn mutes(glide: &RuntimeHandle) {
        glide.cmd_tx.send(AppCommand::ToggleMic).unwrap();
    }

    /// What the bar is like after everything that the window has heard.
    fn bar_is(told: &[UiEvent]) -> crate::BarMode {
        let (mut wave, mut mic) = (WaveMode::Idle, false);
        for event in told {
            match event {
                UiEvent::Status { wave: now, .. } => wave = *now,
                UiEvent::MicState(on) => mic = *on,
                _ => {}
            }
        }
        crate::bar_mode(wave, mic)
    }

    /// “Stopp!”, and then they turn off the microphone. Google has the words a second later, and
    /// until then the voice holds the next step still.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_just_before_the_microphone_is_turned_off_holds_the_steps() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        for tells in [false, true] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("MuteStop{tells}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).as_deref() == Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", clicks_at("Namn", 100)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![(900, call("b", clicks_at("Skicka", 300)))],
                _ if sound(msg).as_deref() == Some("stopp") && tells => vec![(300, voice(true)), (1300, voice(false)), (1600, heard("Stopp!"))],
                _ if sound(msg).as_deref() == Some("stopp") => vec![(1600, heard("Stopp!"))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            say(&glide, "stopp", 600).await;
            mutes(&glide);
            tokio::time::sleep(Duration::from_millis(3000)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), 1, "{tells}: {:?} {:#?}", done_on(&pc), bar(&ui));
        }
    }

    /// “Nej, skicka inte!”, and then they turn it off. The AI asks for the next step before Google has
    /// heard that they are done, so that isn't because of what they said.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_step_just_after_the_microphone_is_turned_off_waits_for_the_words() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "MuteNo", move |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", clicks_at("Namn", 100)))],
            _ if sound(msg).as_deref() == Some("nej") => {
                vec![(300, voice(true)), (750, call("b", clicks_at("Skicka", 300))), (1000, voice(false)), (1600, heard("Nej, skicka inte!"))]
            }
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        say(&glide, "nej", 600).await;
        mutes(&glide);
        let (_, b) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert_eq!(done_on(&pc).len(), 1, "{:?} {b} {:#?}", done_on(&pc), bar(&ui));
    }

    /// What the last words led to often comes before the words. It's done, and only once, also when
    /// Google never says that they are done, since it only heard that the sound was over.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_said_last_is_done_when_the_microphone_is_off() {
        let voice = |on: bool| json!({"voiceActivity": {"type": if on { "ACTIVITY_START" } else { "ACTIVITY_END" }}});
        for tells in [true, false] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("MuteLast{tells}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => {
                    let is_over = tells.then(|| (1000, voice(false)));
                    [(300, voice(true))].into_iter().chain(is_over).chain([(1500, call("a", clicks_at("Spara", 100))), (1650, heard("Klicka på Spara"))]).collect()
                }
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "klicka", 700).await;
            mutes(&glide);
            let (_, a) = when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(1000)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), 1, "{tells}: {:?} {a} {:#?}", done_on(&pc), bar(&ui));
        }
    }

    /// Someone who turns it off with the button has Glide's own window in front, and there Escape goes
    /// by what the bar shows. So that has Stop for as long as something may come of what they said.
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_is_in_the_bar_until_the_last_words_have_led_to_something() {
        use crate::BarMode::{Busy, Idle};
        for (name, talks, something, right) in [("MuteMay0", true, true, &[Busy, Idle][..]), ("MuteMay1", true, false, &[Busy, Idle]), ("MuteMay2", false, false, &[Idle])] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() && something => vec![(1200, heard("Skicka mejlet")), (2500, call("a", clicks_at("Skicka", 100)))],
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            if talks {
                say(&glide, "skicka", 400).await;
            }
            let mut told: Vec<UiEvent> = ui.try_iter().collect();
            mutes(&glide);
            until_told(&ui, &mut told, |event| matches!(event, UiEvent::MicState(false))).await;
            let mut was = Vec::new();
            for _ in 0..90 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                told.extend(ui.try_iter());
                was.push(bar_is(&told));
            }
            was.dedup();
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(was, right, "{name}: {:?}", done_on(&pc));
        }
    }

    /// They turn it off in the middle of a task, and write that they want something else. The AI asks
    /// for the next step before it has read that.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_step_for_what_was_said_isnt_done_after_new_words_in_writing() {
        let pc = Desktop::default();
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "MuteOld", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ if sound(msg).as_deref() == Some("fyll i") => vec![(300, heard("Fyll i formuläret")), (340, call("a", clicks_at("Namn", 100)))],
            _ if words(msg) == Some("gör om det från början") => vec![(60, call("b", clicks_at("Skicka", 300)))],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        say(&glide, "fyll i", 200).await;
        when(&log, answered("a")).await;
        mutes(&glide);
        until(|| ui.try_iter().any(|event| matches!(event, UiEvent::MicState(false)))).await;
        write(&glide, "gör om det från början");
        let (_, b) = when(&log, answered("b")).await;
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        assert!(b.contains("something new since") && done_on(&pc).len() == 1, "{:?} {b}", done_on(&pc));
    }

    /// They say what to do, turn it off and regret it: before Google has the words, and after that.
    /// Or the AI is in the middle of saying something about its next step.
    #[tokio::test(flavor = "multi_thread")]
    async fn escape_ends_a_task_also_without_the_microphone() {
        for (name, off_after, escape_after) in [("MuteEsc0", 0, 400), ("MuteEsc1", 0, 1300), ("MuteEsc2", 1500, 4000)] {
            let pc = Desktop::default();
            let talks = off_after > 0;
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() && talks => vec![(300, heard("Fyll i det och skicka")), (340, call("a", waits(1)))],
                _ if sound(msg).is_some() => vec![(1200, heard("Skicka mejlet")), (2500, call("b", clicks_at("Skicka", 100)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => vec![
                    (300, piece("Nu är namnet ifyllt. ")),
                    (1500, piece("Då skickar jag det.")),
                    (5500, call("b", clicks_at("Skicka", 300))),
                ],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "skicka", 400).await;
            if talks {
                when(&log, answered("a")).await;
            }
            tokio::time::sleep(Duration::from_millis(off_after)).await;
            mutes(&glide);
            tokio::time::sleep(Duration::from_millis(escape_after)).await;
            pc.world().person_presses_escape();
            tokio::time::sleep(Duration::from_millis(3000)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(done_on(&pc).is_empty(), "{name}: {:?} {:#?}", done_on(&pc), bar(&ui));
        }
    }

    /// The line breaks just after they have said what to do and turned it off: when Google has the
    /// words, or before that. Or Google was about to say goodbye, or can't be reached at all.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_said_before_the_microphone_was_turned_off_isnt_lost_with_the_line() {
        for (name, how) in [("MuteLine0", "words"), ("MuteLine1", "sound"), ("MuteLine2", "goodbye"), ("MuteLine3", "no line")] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), name, move |n, msg| match () {
                _ if msg.get("setup").is_some() && how == "no line" => vec![(1500, json!("1011"))],
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if n == 0 && sound(msg).is_some() => match how {
                    "words" => vec![(900, heard("Klicka på Spara")), (1300, json!("1011"))],
                    "sound" => vec![(900, json!("1011"))],
                    _ => vec![(0, json!({"goAway": {"timeLeft": "50s"}})), (1300, heard("Klicka på Spara")), (1700, call("a", clicks_at("Spara", 100)))],
                },
                _ if n == 1 && (sound(msg).is_some() || words(msg).is_some_and(|w| w.contains("Klicka på Spara"))) => vec![(600, call("a", clicks_at("Spara", 100)))],
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            if how == "no line" {
                mutes(&glide);
                tokio::time::sleep(Duration::from_millis(300)).await;
            } else {
                listen(&glide, &log).await;
            }
            say(&glide, "klicka", 400).await;
            mutes(&glide);
            tokio::time::sleep(Duration::from_millis(5000)).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            let said = bar(&ui);
            match how {
                "no line" => assert!(said.iter().any(|text| text.starts_with("ERROR")), "{said:#?}"),
                _ => assert_eq!(done_on(&pc).len(), 1, "{how}: {:?} {said:#?} {:#?}", done_on(&pc), sent(&log)),
            }
        }
    }

    /// It's turned on and off again while a step takes its time, or there is no microphone to turn on.
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_is_in_the_bar_as_long_as_a_step_is_done() {
        for (name, there_is_one) in [("MuteOnOff", true), ("MuteNone", false)] {
            let mic_device = if there_is_one { String::new() } else { "gone".into() };
            let (glide, ui, log) = glide_on(Desktop::default(), AppConfig { mic_device, ..quietly(true) }, name, |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if words(msg).is_some() => vec![(0, call("a", waits(5)))],
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            write(&glide, "vänta på att den blir klar");
            let mut told = Vec::new();
            until_told(&ui, &mut told, |event| matches!(event, UiEvent::Status { wave: WaveMode::Acting, .. })).await;
            for _ in 0..2 {
                mutes(&glide);
                tokio::time::sleep(Duration::from_millis(400)).await;
                told.extend(ui.try_iter());
                assert_eq!(bar_is(&told), crate::BarMode::Busy, "{name}");
            }
            let has_an_error = told.iter().any(|event| matches!(event, UiEvent::Error(_)));
            assert_eq!(has_an_error, !there_is_one, "{name}");
            let (_, result) = when(&log, answered("a")).await;
            until_told(&ui, &mut told, |event| matches!(event, UiEvent::ReplyDelta(_))).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            told.extend(ui.try_iter());
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert!(has_waited(&result) && bar_is(&told) == crate::BarMode::Idle, "{name}: {result} {:?}", bar_is(&told));
        }
    }

    /// Something is opened early and takes its time. The bar says so, and when it's up, it doesn't
    /// say that Glide listens.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_app_that_is_opened_early_is_shown_without_the_microphone_too() {
        use crate::made_up::Window;
        let pc = Desktop::default();
        let notepad = Window { id: 300, app: "notepad.exe", pid: 1300, screen: 0, field: Some(("text", true)) };
        pc.world().apps.insert("notepad".into(), (Duration::from_millis(2500), notepad));
        let (glide, ui, log) = glide_on(pc.clone(), quietly(true), "MuteEarly", |_, msg| match () {
            _ if msg.get("setup").is_some() => vec![ready()],
            _ => vec![],
        }).await;
        listen(&glide, &log).await;
        until(|| glide_core::app_index::cached_app_count() > 0).await;
        glide.mic.send(MicEvent::PartialWav("Öppna anteckningar och skriv".into())).unwrap();
        say(&glide, "öppna", 500).await;
        until(|| !done_on(&pc).is_empty()).await;
        mutes(&glide);
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut told: Vec<UiEvent> = ui.try_iter().collect();
        assert_eq!(bar_is(&told), crate::BarMode::Busy);
        let off = told.len();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        told.extend(ui.try_iter());
        let _ = glide.cmd_tx.send(AppCommand::Shutdown);
        let listens = |event: &UiEvent| matches!(event, UiEvent::Status { wave: WaveMode::Listening, .. });
        assert!(bar_is(&told) == crate::BarMode::Idle && !told[off..].iter().any(listens), "{:?}", bar_is(&told));
    }

    /// The question stays when the microphone is turned off, and what is allowed is done.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_question_can_be_answered_when_the_microphone_is_off() {
        for allow in [true, false] {
            let pc = Desktop::default();
            let (glide, ui, log) = glide_as_set(pc.clone(), quietly(false), &format!("MuteAsk{allow}"), |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(300, heard("Skicka mejlet")), (340, call("a", json!([{"action": "click", "target": "Skicka", "x": 100, "y": 500, "effect": "send"}])))],
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "skicka", 200).await;
            let prompt = asked(&ui).await;
            mutes(&glide);
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = prompt.reply.send(allow);
            match allow {
                true => drop(when(&log, answered("a")).await),
                // As for a written request, it's over then.
                false => until(|| bar(&ui).iter().any(|text| text.starts_with("ERROR"))).await,
            }
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), usize::from(allow));
        }
    }

    /// Many times in the middle of a task. And no picture goes while the AI talks, since that may cut
    /// it off.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_microphone_may_be_turned_off_and_on_at_any_time() {
        use base64::Engine;
        let loud: Vec<u8> = (0..2400).flat_map(|i| (((i as f32 * 0.25).sin() * 10000.0) as i16).to_le_bytes()).collect();
        let talks = json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {"data": base64::engine::general_purpose::STANDARD.encode(loud)}}]}}});
        for times in [2, 5] {
            let (pc, talks) = (Desktop::default(), talks.clone());
            let (glide, ui, log) = glide_on(pc.clone(), quietly(true), &format!("MuteMany{times}"), move |_, msg| match () {
                _ if msg.get("setup").is_some() => vec![ready()],
                _ if sound(msg).is_some() => vec![(300, heard("Fyll i formuläret")), (340, call("a", clicks_at("Namn", 100)))],
                _ if answer(msg).is_some_and(|(id, _)| id == "a") => (2..25).map(|n| (n * 100, talks.clone())).chain([(2600, call("b", clicks_at("Adress", 200)))]).collect(),
                _ if answer(msg).is_some() => vec![(100, says("Klart."))],
                _ => vec![],
            }).await;
            listen(&glide, &log).await;
            say(&glide, "fyll i", 200).await;
            let (done, _) = when(&log, answered("a")).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            for _ in 0..times {
                mutes(&glide);
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            when(&log, answered("b")).await;
            until(|| shown_answer(&ui).contains("Klart")).await;
            let _ = glide.cmd_tx.send(AppCommand::Shutdown);
            assert_eq!(done_on(&pc).len(), 2, "{times}: {:?}", done_on(&pc));
            let log = log.lock().unwrap();
            assert!(log.iter().all(|(_, connection, _)| *connection == 0));
            let while_it_talks = |at: &Instant| *at > done + Duration::from_millis(400) && *at < done + Duration::from_millis(2600);
            assert!(!log.iter().any(|(at, _, msg)| is_a_picture(msg) && while_it_talks(at)), "{times}");
        }
    }
}
