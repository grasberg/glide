//! Pure-Rust Glide desktop agent runtime & executor.
//!
//! Enforces every Glide security & consent rule:
//! 1. Local built-in commands & numbered UIA controls run 100% locally with zero model/network calls.
//! 2. Validate the entire batch via `glide_core::validate::validate_steps` BEFORE any action.
//! 3. Probe click targets via `glide-uia.exe` and risk-classify every step via `glide_core::controls::classify_cost`.
//! 4. Mandatory approvals cannot be bypassed; text is sanitized with `glide_core::approval::visible`.
//! 5. No timer, model response, or synthetic event can approve an action (timeout = deny).
//! 6. Recheck cancellation, focus (`guard_key_area`), target pixels (`patch_matches_data_url`),
//!    and user takeover (mouse clicks, keystrokes, typing) before every step.
//! 7. Verify scroll movement (`scroll_check_data_url`) and never auto-retry clicks or typing.

use glide_core::lang::t;
use glide_core::tf;
use crate::audio_io::{AudioPlayer, MicCapture, MicEvent};
use crate::config::{AppConfig, Provider, ReviewMode, SpeechMode, WorkflowStore};
use crate::overlay::{NumberBadge, OverlayAnnotation, OverlayHandle};
use crate::providers::{
    build_system_prompt, call_provider, grid_for, spawn_gemini_live, Grid, verify_connection, ChatMessage,
    LiveClientInput, LiveServerEvent,
};
use crate::servers::{UiaClient, UiaControlItem, WhisperManager};
use crate::theme::WaveMode;
use glide_core::bounds::{guard_key_area, KeyAreaResult};
use glide_core::commands::StepOut;
use glide_core::controls::LayoutInput;
use glide_core::numbers_cmd::NumberCmd;
use glide_core::system::MonitorRect;
use glide_core::validate::{draws, Step};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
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
    MicState(bool),
    NumbersActive(usize),
    MonitorsUpdated(Vec<MonitorRect>, usize),
    VerifyResult(Result<String, String>),
    ModelList {
        provider: Provider,
        result: Result<Vec<String>, String>,
    },
    DiagnosticReport(String),
    WhisperDownloadProgress {
        model_id: String,
        downloaded: u64,
        total: u64,
    },
    WhisperDownloadDone {
        model_id: String,
        result: Result<String, String>,
    },
    WhisperModelDeleted(String),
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
    UpdateConfig(AppConfig),
    SelectScreen(usize),
    VerifyConfig(AppConfig),
    /// Ask the provider for every model it has. Only when someone asks to see them.
    ListModels(AppConfig),
    RunSelfCheck,
    DownloadWhisperModel(String),
    CancelWhisperDownload,
    DeleteWhisperModel(String),
    Shutdown,
}

pub struct RuntimeHandle {
    pub cmd_tx: mpsc::UnboundedSender<AppCommand>,
    pub cancel_flag: Arc<AtomicBool>,
    pub audio_level: Arc<AtomicU32>,
    pub last_target_hwnd: Arc<AtomicU64>,
    pub person: Arc<Person>,
}

/// What the person is doing in Glide while it works. The window tells, and
/// Glide waits instead of typing over them.
#[derive(Default)]
pub struct Person {
    /// They are writing in the bar.
    pub writing: AtomicBool,
    /// They hold the shortcut to talk.
    pub shortcut: AtomicBool,
    /// They said or wrote something that the running task hasn't read.
    pub new_words: AtomicBool,
    /// The current task has done something on the desktop.
    acted: AtomicBool,
    /// The first part of a sentence, done while they were still saying it.
    early: EarlyPart,
    /// The app Glide opened before a live AI asked for it.
    opened_early: std::sync::Mutex<Option<OpenedEarly>>,
}

struct OpenedEarly {
    app: String,
    window: u64,
    at: std::time::Instant,
}

/// What Glide did before a sentence was finished, so the rest of the sentence
/// doesn't make it happen twice.
#[derive(Default)]
struct EarlyPart(std::sync::Mutex<Early>);

#[derive(Default)]
struct Early {
    /// The sentence isn't finished, or its last words haven't been read.
    open: bool,
    done: Option<String>,
}

impl EarlyPart {
    fn begin(&self) {
        *self.0.lock().unwrap() = Early { open: true, done: None };
    }

    fn done(&self, what: &str) {
        let mut early = self.0.lock().unwrap();
        if early.open {
            early.done = Some(what.to_string());
        }
    }

    /// The whole sentence is here. Says what was already done.
    fn take(&self) -> Option<String> {
        std::mem::take(&mut *self.0.lock().unwrap()).done
    }
}

/// How a request begins.
enum Start {
    /// It was said or written just now.
    New,
    /// It goes on with an interrupted request, in the person's own words.
    GoesOn(String),
    /// It's the first part of a sentence the person is still saying.
    Early,
}

impl Person {
    fn opened(&self, app: &str, window: u64) {
        *self.opened_early.lock().unwrap() = Some(OpenedEarly {
            app: glide_core::commands::map_app_name_pub(app),
            window,
            at: std::time::Instant::now(),
        });
    }

    /// The window to use when the live AI opens the same app. Works once.
    fn take_opened(&self, app: &str) -> Option<u64> {
        let mut early = self.opened_early.lock().unwrap();
        let app = glide_core::commands::map_app_name_pub(app);
        early
            .take_if(|e| e.app == app)
            .filter(|e| e.at.elapsed() < std::time::Duration::from_secs(20))
            .map(|e| e.window)
    }

    fn busy(&self) -> bool {
        self.writing.load(Ordering::SeqCst) || self.shortcut.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turned {
    /// They aren't using Glide.
    No,
    /// They were, and are done.
    Back,
    /// They have something to say about the task.
    NewWords,
}

/// Wait while the person writes or talks to Glide.
async fn let_person_finish(person: &Person, cancel: &AtomicBool, say: impl Fn(&str)) -> Turned {
    let new_words = || person.new_words.load(Ordering::SeqCst);
    if new_words() {
        return Turned::NewWords;
    }
    let in_glide = glide_core::system::active_window_pid() == std::process::id();
    if !in_glide && !person.shortcut.load(Ordering::SeqCst) {
        return Turned::No;
    }
    // Give the window time to tell what they are doing there.
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    if person.busy() {
        say(t("Waiting for you…", "Väntar på dig…"));
        while person.busy() && !new_words() && !cancel.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
    }
    if new_words() {
        Turned::NewWords
    } else {
        Turned::Back
    }
}

/// What the person has said to the running task and it hasn't read.
async fn words_on_the_way(
    person: &Person,
    steer_rx: &mut mpsc::UnboundedReceiver<String>,
) -> Option<String> {
    let mut words = Vec::new();
    while let Ok(more) = steer_rx.try_recv() {
        words.push(more);
    }
    if words.is_empty() && person.new_words.load(Ordering::SeqCst) {
        // The window has seen them, and they are on their way here.
        let wait = std::time::Duration::from_secs(1);
        words.extend(tokio::time::timeout(wait, steer_rx.recv()).await.ok().flatten());
    }
    person.new_words.store(false, Ordering::SeqCst);
    (!words.is_empty()).then(|| words.join(" | "))
}

/// Go back to `hwnd` after the person used Glide. Returns the new starting
/// point for noticing that they take over.
async fn go_back_to(hwnd: u64) -> (u64, u64) {
    if hwnd != 0 && glide_core::system::focus_window(hwnd) {
        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
    }
    (glide_core::system::clicks_count(), glide_core::system::strokes_count())
}

/// What the AI is told when someone presses Continue.
fn continue_text(request: &str) -> String {
    format!(
        "Continue with this earlier request: “{request}”. Some of it may already be done. \
         Look at the screen first, and don’t repeat what is already done."
    )
}

/// The request as the AI gets it, when Glide did the first part early.
fn after_early_part(request: &str, done: Option<&str>) -> String {
    match done {
        Some(done) => format!(
            "{request}\n\n[Glide already did the first part while the person was still speaking: \
             {done}. Don’t do that again. Go on with the rest.]"
        ),
        None => request.to_string(),
    }
}

/// What to do now with the words so far. After a pause the words may be all
/// there is. In the middle of a word only a first part that has ended counts.
fn early_words(words: &str, paused: bool, lang: &str, allow_all: bool) -> Option<String> {
    let whole = || {
        let step = step_out_to_step(glide_core::commands::parse_local_with_options(words, lang, allow_all)?);
        let harmless = !glide_core::controls::needs_review(&step.action, step.text.as_deref());
        harmless.then(|| words.to_string())
    };
    paused
        .then(whole)
        .flatten()
        .or_else(|| glide_core::commands::first_part(words, lang, allow_all))
}

/// True when Whisper can read the words twice between a pause and the end of the
/// sentence, about half a second later. Otherwise the end would have to wait.
fn time_to_read_ahead(whisper_takes: std::time::Duration) -> bool {
    whisper_takes <= std::time::Duration::from_millis(265)
}

/// Helps Whisper with the first words, which are often the name of an app.
fn early_hint(lang: &str) -> &'static str {
    match lang {
        "sv" => "Öppna Chrome, Edge, Firefox, Spotify, Word, Excel, Outlook, Teams, Anteckningar och Utforskaren. Skrolla ner.",
        _ => "Open Chrome, Edge, Firefox, Spotify, Word, Excel, Outlook, Teams, Notepad and File Explorer. Scroll down.",
    }
}

/// The app that someone is asking a live AI to open, once the words after it
/// show that the name is complete. Nothing else is done before the live AI has
/// heard it all: it does the whole sentence, and only opening can safely happen
/// before that.
fn app_for_live(words: &str, lang: &str, allow_all: bool) -> Option<String> {
    let part = glide_core::commands::first_part(words, lang, allow_all)?;
    let step = step_out_to_step(glide_core::commands::parse_local_with_options(&part, lang, allow_all)?);
    let app = (step.action == "open").then_some(step.text)??;
    let app = glide_core::commands::heard_app(&app);
    can_open(&app, allow_all).then_some(app)
}

/// Whose turn it is in a live conversation, and which sentence is being said.
#[derive(Default)]
struct LiveTurn {
    sentence: u64,
    /// This sentence has already led to something.
    acted: bool,
    /// The AI is talking or using the desktop.
    ai: bool,
    /// It has asked for steps and hasn't said anything since.
    steps: bool,
}

impl LiveTurn {
    /// Only the start of a sentence is read here: 6 seconds of 16 kHz sound.
    const START_BYTES: usize = 6 * 32_000;

    fn next_sentence(&mut self) {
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

    fn ai_asks_for_steps(&mut self) {
        self.ai_begins();
        self.steps = true;
    }

    fn ai_talks(&mut self) {
        self.ai_begins();
        self.steps = false;
    }

    /// Google also says this right after it asks for steps, and then goes on
    /// when they are done.
    fn ai_pauses(&mut self) {
        if !std::mem::take(&mut self.steps) {
            self.ai = false;
        }
    }

    fn person_begins(&mut self) {
        self.ai = false;
        self.steps = false;
    }

    fn may_listen(&self) -> bool {
        !self.ai && !self.acted
    }

    fn may_open(&self, sentence: u64) -> bool {
        self.may_listen() && sentence == self.sentence
    }
}

/// Open an app that someone has asked a live AI for, while they are still talking.
#[allow(clippy::too_many_arguments)]
fn open_early(
    app: String,
    cfg: &Arc<Mutex<AppConfig>>,
    uia: &Arc<Mutex<UiaClient>>,
    overlay: &OverlayHandle,
    last_target: &Arc<AtomicU64>,
    cancel: &Arc<AtomicBool>,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
    person: &Arc<Person>,
) -> tokio::task::JoinHandle<()> {
    let (cfg, uia, overlay, last_target) = (cfg.clone(), uia.clone(), overlay.clone(), last_target.clone());
    let (cancel, ui_tx, repaint, person) = (cancel.clone(), ui_tx.clone(), repaint.clone(), person.clone());
    tokio::spawn(async move {
        let c = cfg.lock().await.clone();
        let step = Step { action: "open".into(), text: Some(app.clone()), ..Default::default() };
        let done = execute_validated_batch(
            vec![step], &c, BatchOrigin::LocalCommand, &[], &uia, &overlay, &last_target,
            &cancel, &ui_tx, &repaint, &person,
        )
        .await;
        // If it didn't work, the live AI tries again and tells why.
        if let Ok(outcome) = done {
            if let Some(screen) = outcome.active_screen {
                cfg.lock().await.screen_index = screen;
            }
            if let Some(window) = outcome.window {
                person.opened(&app, window);
            }
        }
        if !cancel.load(Ordering::SeqCst) {
            let _ = ui_tx.send(UiEvent::Status {
                text: t("Gemini Live listening…", "Gemini Live lyssnar…").into(),
                wave: WaveMode::Listening,
            });
            (repaint)();
        }
    })
}

/// Is this surely something Glide can open? A name that only resembles an app
/// may be misheard, and the whole sentence tells better.
fn can_open(name: &str, allow_all: bool) -> bool {
    let heard = glide_core::app_index::norm_alnum(name);
    glide_core::commands::is_known_app(&glide_core::commands::map_app_name_pub(name))
        || glide_core::app_index::find_app(name, allow_all)
            .is_some_and(|app| app.compact.contains(&heard))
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

/// How long a drawing stays if nobody does anything.
const DRAWING_LASTS: std::time::Duration = std::time::Duration::from_secs(30);

/// The window the person works in, also while they use Glide.
fn window_in_use(last_target: &AtomicU64) -> u64 {
    if glide_core::system::active_window_pid() == std::process::id() {
        last_target.load(Ordering::Relaxed)
    } else {
        glide_core::system::active_window()
    }
}

/// Take a drawing away when it no longer points at the right thing: the person
/// clicked, another window came forward, or its time is up.
fn watch_drawing(overlay: &OverlayHandle, number: u64, last_target: &Arc<AtomicU64>) {
    let (overlay, last_target) = (overlay.clone(), last_target.clone());
    tokio::spawn(async move {
        let shown = std::time::Instant::now();
        let window = window_in_use(&last_target);
        let mut clicks = glide_core::system::clicks_count();
        while overlay.drawing_is_up(Some(number)) {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            let mut clicked = glide_core::system::clicks_count() != clicks;
            if clicked {
                // Windows tells a moment later that the click was in Glide.
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                if glide_core::system::active_window_pid() == std::process::id() {
                    clicks = glide_core::system::clicks_count();
                    clicked = false;
                }
            }
            if clicked || shown.elapsed() >= DRAWING_LASTS || window_in_use(&last_target) != window {
                overlay.clear_drawing(Some(number));
            }
        }
    });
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

/// The smallest listed control at a place, to name what Glide clicks.
fn control_at(refs: &[BoundControlRef], x: f64, y: f64) -> Option<&str> {
    refs.iter()
        .map(|b| &b.item)
        .filter(|c| x >= c.left && y >= c.top && x < c.left + c.w && y < c.top + c.h)
        .min_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
        .map(|c| c.name.as_str())
        .filter(|n| !n.is_empty())
}

/// What the bar says during a step. Never the AI's own words (ASK-4).
fn progress_text(s: &Step, name: Option<&str>, number: usize, count: usize) -> String {
    let short = |text: &str| {
        let seen = glide_core::approval::visible(text.trim()).replace('\n', " ");
        match seen.char_indices().nth(24) {
            Some((end, _)) => format!("{}…", &seen[..end]),
            None => seen,
        }
    };
    let words = s.text.as_deref().unwrap_or("");
    let what = match s.action.as_str() {
        "open" => tf!("Opening {}", "Öppnar {}", short(words)),
        "click" | "click_control" | "double_click" | "right_click" => match name {
            Some(name) => tf!("Clicking “{}”", "Klickar på ”{}”", short(name)),
            None => t("Clicking", "Klickar").to_string(),
        },
        "type" => t("Typing", "Skriver").to_string(),
        "press" => tf!("Pressing {}", "Trycker {}", glide_core::approval::key_names(words)),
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
            let pressed = glide_core::system::escape_pressed();
            if pressed && !held && glide_core::system::active_window_pid() != std::process::id() {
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

/// Ends when someone presses Stop.
async fn until_cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::SeqCst) {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
}

/// Wait for a stopped task to end. Only then may the stop flag be cleared,
/// or the task would carry on, and a new request would go to it and be lost.
async fn end_stopped_task(active: &mut Option<ActiveTaskHandle>, cancel: &AtomicBool) {
    if !cancel.load(Ordering::SeqCst) {
        return;
    }
    if let Some(mut t) = active.take() {
        let wait = std::time::Duration::from_secs(5);
        if tokio::time::timeout(wait, &mut t.join).await.is_err() {
            t.join.abort();
            let _ = t.join.await;
        }
    }
}

/// Start the Tokio background worker that owns audio I/O, overlays, local servers, AI providers, and Win32 execution.
pub fn spawn_runtime(
    initial_cfg: AppConfig,
    ui_tx: std::sync::mpsc::Sender<UiEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    // Only to look at Glide's own pages with `--allow-capture`.
    allow_capture: bool,
) -> RuntimeHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<AppCommand>();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let working = Arc::new(Working::default());
    let person = Arc::new(Person::default());
    let person_bg = person.clone();
    let overlay = OverlayHandle::spawn(allow_capture);
    watch_escape(working.clone(), overlay.clone(), cancel_flag.clone(), cmd_tx.clone());
    let audio_level = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let last_target_hwnd = Arc::new(AtomicU64::new(0));

    let cancel_bg = cancel_flag.clone();
    let level_bg = audio_level.clone();
    let target_bg = last_target_hwnd.clone();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("glide-worker")
            .build()
            .expect("Failed to start Tokio runtime");

        rt.block_on(async move {
            let http = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                // A key goes to its own company only, never on to another address.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());

            let cfg = Arc::new(Mutex::new(initial_cfg));
            let whisper = Arc::new(Mutex::new(WhisperManager::new()));
            let uia = Arc::new(Mutex::new(UiaClient::new()));
            let history = Arc::new(Mutex::new(Vec::<ChatMessage>::new()));
            let workflows = Arc::new(Mutex::new(WorkflowStore::load()));
            let numbers = Arc::new(Mutex::new(NumberOverlayState::default()));

            let mut active_mic: Option<MicCapture> = None;
            let mut active_live_tx: Option<mpsc::UnboundedSender<LiveClientInput>> = None;
            // The duplex model only listens, so typed text goes to the main AI.
            let mut live_takes_text = true;
            let mut active_player: Option<AudioPlayer> = None;
            let (mic_tx, mut mic_rx) = mpsc::unbounded_channel::<MicEvent>();
            let (live_ev_tx, mut live_ev_rx) = mpsc::unbounded_channel::<LiveServerEvent>();

            let emit = |ev: UiEvent| {
                let _ = ui_tx.send(ev);
                (repaint)();
            };

            let monitors = glide_core::system::enum_monitors();
            {
                let c = cfg.lock().await;
                let (accent, bg, text) = c.overlay_style.colors();
                overlay.set_theme(accent, bg, text);
                let idx = c.screen_index.min(monitors.len().saturating_sub(1));
                emit(UiEvent::MonitorsUpdated(monitors, idx));
            }
            // Warm the Windows app index in the background so the first "open" command is instant.
            std::thread::spawn(|| {
                glide_core::app_index::warm_app_index();
            });

            // Adaptive video frame ticker for Gemini Live mode (1/2/4 fps with frame-diff skip)
            let mut active_live_fps = cfg.lock().await.live_video_fps.clamp(1, 4);
            let mut live_video_tick = tokio::time::interval(std::time::Duration::from_millis(
                1000 / (active_live_fps as u64),
            ));
            live_video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_live_frame: Option<String> = None;

            // Single-task steering state (enforces RUN-3: only one task controls desktop at a time)
            let mut active_task: Option<ActiveTaskHandle> = None;
            // Tracks an early mid-sentence local command so final transcript won't run it twice
            let mut last_early_local_cmd: Option<String> = None;
            // The sentence as it was at the last pause, being written down in case it was over.
            let mut read_ahead: Option<tokio::task::JoinHandle<Result<String, String>>> = None;
            // How long Whisper needs on this PC.
            let mut whisper_takes = std::time::Duration::MAX;
            // The same for Gemini Live: Whisper reads the first words beside it.
            let mut live_turn = LiveTurn::default();
            let mut live_opening: Option<tokio::task::JoinHandle<()>> = None;
            let live_reading = Arc::new(AtomicBool::new(false));
            let (live_app_tx, mut live_app_rx) = mpsc::unbounded_channel::<(u64, String)>();
            // Cancel token for an active Whisper model download
            let mut whisper_dl_cancel: Option<Arc<AtomicBool>> = None;
            // The microphone is on for a test: what it hears is only shown.
            let mut mic_test = false;

            loop {
                working.live.store(active_live_tx.is_some(), Ordering::SeqCst);
                tokio::select! {
                    Some(cmd) = cmd_rx.recv() => {
                        match cmd {
                            AppCommand::Shutdown => {
                                cancel_bg.store(true, Ordering::SeqCst);
                                if let Some(ref c) = whisper_dl_cancel {
                                    c.store(true, Ordering::SeqCst);
                                }
                                overlay.shutdown();
                                if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                if let Some(ltx) = active_live_tx.take() { let _ = ltx.send(LiveClientInput::Stop); }
                                whisper.lock().await.stop().await;
                                uia.lock().await.stop().await;
                                break;
                            }
                            AppCommand::StopAll => {
                                cancel_bg.store(true, Ordering::SeqCst);
                                overlay.clear();
                                {
                                    let mut n = numbers.lock().await;
                                    n.active = false;
                                    n.targets.clear();
                                }
                                emit(UiEvent::NumbersActive(0));
                                if let Some(ref p) = active_player { p.interrupt(); }
                                // A half sentence must not become a new request.
                                if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                while mic_rx.try_recv().is_ok() {}
                                mic_test = false;
                                person_bg.new_words.store(false, Ordering::SeqCst);
                                person_bg.early.take();
                                if let Some(ltx) = active_live_tx.take() { let _ = ltx.send(LiveClientInput::Stop); }
                                active_player = None;
                                level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                emit(UiEvent::MicState(false));
                                emit(UiEvent::Status { text: t("Stopped.", "Stoppat.").into(), wave: WaveMode::Idle });
                                // It has to end before anyone clears the stop flag.
                                if let Some(opening) = live_opening.take() { let _ = opening.await; }
                            }
                            AppCommand::ToggleNumbers => {
                                let is_on = numbers.lock().await.active;
                                let c = cfg.lock().await.clone();
                                if is_on {
                                    hide_numbers(&numbers, &overlay, &ui_tx, &repaint).await;
                                } else {
                                    match show_numbers(&c, &uia, &numbers, &overlay, &target_bg, &ui_tx, &repaint).await {
                                        Ok(msg) => emit(UiEvent::Status { text: msg, wave: WaveMode::Idle }),
                                        Err(e) => emit(UiEvent::Error(e)),
                                    }
                                }
                            }
                            AppCommand::UpdateConfig(new_cfg) => {
                                let _ = new_cfg.save();
                                let (accent, bg, text) = new_cfg.overlay_style.colors();
                                overlay.set_theme(accent, bg, text);
                                let new_fps = new_cfg.live_video_fps.clamp(1, 4);
                                if new_fps != active_live_fps {
                                    active_live_fps = new_fps;
                                    live_video_tick = tokio::time::interval(
                                        std::time::Duration::from_millis(1000 / (new_fps as u64)),
                                    );
                                    live_video_tick.set_missed_tick_behavior(
                                        tokio::time::MissedTickBehavior::Skip,
                                    );
                                }
                                #[cfg(windows)]
                                {
                                    let _ = glide_core::system::set_open_at_login(new_cfg.open_at_login);
                                }
                                *cfg.lock().await = new_cfg;
                            }
                            AppCommand::SelectScreen(idx) => {
                                let mons = glide_core::system::enum_monitors();
                                let clamped = idx.min(mons.len().saturating_sub(1));
                                {
                                    let mut c = cfg.lock().await;
                                    c.screen_index = clamped;
                                    let _ = c.save();
                                }
                                emit(UiEvent::MonitorsUpdated(mons, clamped));
                            }
                            AppCommand::VerifyConfig(test_cfg) => {
                                let http_c = http.clone();
                                let ui_c = ui_tx.clone();
                                let rp = repaint.clone();
                                tokio::spawn(async move {
                                    let res = verify_connection(&http_c, &test_cfg).await;
                                    let _ = ui_c.send(UiEvent::VerifyResult(res));
                                    (rp)();
                                });
                            }
                            AppCommand::ListModels(list_cfg) => {
                                let http_c = http.clone();
                                let ui_c = ui_tx.clone();
                                let rp = repaint.clone();
                                tokio::spawn(async move {
                                    let result = crate::models::fetch_all(&http_c, &list_cfg).await;
                                    let _ = ui_c.send(UiEvent::ModelList {
                                        provider: list_cfg.provider,
                                        result,
                                    });
                                    (rp)();
                                });
                            }
                            AppCommand::RunSelfCheck => {
                                let report = run_diagnostics(&cfg, &uia).await;
                                emit(UiEvent::DiagnosticReport(report));
                            }
                            AppCommand::DownloadWhisperModel(model_id) => {
                                if let Some(prev) = whisper_dl_cancel.take() {
                                    prev.store(true, Ordering::SeqCst);
                                }
                                let dl_cancel = Arc::new(AtomicBool::new(false));
                                whisper_dl_cancel = Some(dl_cancel.clone());
                                let ui_dl = ui_tx.clone();
                                let rp_dl = repaint.clone();
                                let cfg_dl = cfg.clone();
                                let id_clone = model_id.clone();
                                tokio::spawn(async move {
                                    let ui_p = ui_dl.clone();
                                    let rp_p = rp_dl.clone();
                                    let id_p = id_clone.clone();
                                    let res = crate::servers::download_whisper_model(
                                        &id_clone,
                                        dl_cancel,
                                        move |downloaded, total| {
                                            let _ = ui_p.send(UiEvent::WhisperDownloadProgress {
                                                model_id: id_p.clone(),
                                                downloaded,
                                                total,
                                            });
                                            (rp_p)();
                                        },
                                    )
                                    .await;
                                    match res {
                                        Ok(_) => {
                                            let mut c = cfg_dl.lock().await;
                                            c.whisper_model = id_clone.clone();
                                            let _ = c.save();
                                            let label = crate::config::find_whisper_spec(&id_clone)
                                                .map(|s| format!("{} ({})", s.label, s.size_label))
                                                .unwrap_or_else(|| id_clone.clone());
                                            let _ = ui_dl.send(UiEvent::WhisperDownloadDone {
                                                model_id: id_clone,
                                                result: Ok(tf!("Ready to use {label}", "{label} är klar att använda")),
                                            });
                                        }
                                        Err(e) => {
                                            let _ = ui_dl.send(UiEvent::WhisperDownloadDone {
                                                model_id: id_clone,
                                                result: Err(e),
                                            });
                                        }
                                    }
                                    (rp_dl)();
                                });
                            }
                            AppCommand::CancelWhisperDownload => {
                                if let Some(c) = whisper_dl_cancel.take() {
                                    c.store(true, Ordering::SeqCst);
                                }
                            }
                            AppCommand::DeleteWhisperModel(model_id) => {
                                let is_active = cfg.lock().await.whisper_model == model_id;
                                if is_active {
                                    whisper.lock().await.stop().await;
                                    let mut c = cfg.lock().await;
                                    c.whisper_model = "base-q5_1".to_string();
                                    let _ = c.save();
                                }
                                if let Err(e) = crate::config::AppConfig::delete_whisper_model(&model_id) {
                                    emit(UiEvent::Error(e));
                                } else {
                                    emit(UiEvent::WhisperModelDeleted(model_id));
                                }
                            }
                            cmd @ (AppCommand::ToggleMic | AppCommand::Talk(_) | AppCommand::TestMic(_)) => {
                                let on = active_mic.is_some();
                                let (want, test) = match cmd {
                                    AppCommand::Talk(want) => (want, false),
                                    AppCommand::TestMic(want) => (want, true),
                                    _ => (!on, false),
                                };
                                // Letting go of the shortcut ends a sentence, not a live conversation.
                                let ends_live = matches!(cmd, AppCommand::Talk(false)) && active_live_tx.is_some();
                                if want == on || ends_live {
                                    continue;
                                }
                                if on {
                                    if let Some(m) = active_mic.take() {
                                        if mic_test {
                                            m.stop_and_discard();
                                        } else {
                                            m.stop_and_flush();
                                        }
                                    }
                                    mic_test = false;
                                    if let Some(ltx) = active_live_tx.take() {
                                        let _ = ltx.send(LiveClientInput::Stop);
                                    }
                                    if let Some(ref p) = active_player {
                                        p.interrupt();
                                    }
                                    active_player = None;
                                    level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                    emit(UiEvent::MicState(false));
                                    emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
                                } else {
                                    // A Stop from before this belongs to the past.
                                    end_stopped_task(&mut active_task, &cancel_bg).await;
                                    cancel_bg.store(false, Ordering::SeqCst);
                                    let mut c = cfg.lock().await.clone();
                                    if test {
                                        // A test never leaves the PC, whatever is chosen.
                                        c.speech_mode = SpeechMode::LocalWhisper;
                                        c.act_while_speaking = false;
                                    }
                                    let gemini_key = c.api_key(Provider::Gemini);
                                    if matches!(c.speech_mode, SpeechMode::GeminiLive | SpeechMode::GeminiStt)
                                        && gemini_key.is_none()
                                    {
                                        emit(UiEvent::Error(
                                            c.missing_key_message(Provider::Gemini, t("Settings → Voice", "Inställningar → Röst")),
                                        ));
                                        continue;
                                    }
                                    let use_live = c.speech_mode == SpeechMode::GeminiLive;
                                    if use_live {
                                        let key = gemini_key.unwrap();
                                        let mons = glide_core::system::enum_monitors();
                                        let mon = mons.get(c.screen_index).copied().unwrap_or(mons[0]);
                                        let sys = build_system_prompt(
                                            &c,
                                            &format!("Screen {} ({}x{})", mon.index + 1, mon.width, mon.height),
                                            Grid::Thousandths,
                                        );
                                        let (ltx, lrx) = mpsc::unbounded_channel();
                                        spawn_gemini_live(
                                            key,
                                            c.gemini_live_model.clone(),
                                            c.gemini_live_voice.clone(),
                                            sys,
                                            lrx,
                                            live_ev_tx.clone(),
                                        );
                                        active_live_tx = Some(ltx);
                                        live_takes_text =
                                            !crate::live_duplex::is_duplex(&c.gemini_live_model);
                                        // Only start speaker output when user wants voice replies (`Text only` stays silent!)
                                        active_player = if c.gemini_live_reply_audio {
                                            AudioPlayer::start(level_bg.clone()).ok()
                                        } else {
                                            None
                                        };
                                    }
                                    let pref = if c.mic_device.trim().is_empty() {
                                        None
                                    } else {
                                        Some(c.mic_device.as_str())
                                    };
                                    // The duplex model talks and listens at once, so it has no turns to follow.
                                    let beside_live = use_live
                                        && !crate::live_duplex::is_duplex(&c.gemini_live_model);
                                    let emit_early = c.act_while_speaking
                                        && (c.speech_mode == SpeechMode::LocalWhisper || beside_live);
                                    if emit_early || c.speech_mode == SpeechMode::LocalWhisper {
                                        // Load it now, or the first sentence is over before it's ready.
                                        let whisper = whisper.clone();
                                        let model = c.whisper_model.clone();
                                        tokio::spawn(async move {
                                            let _ = whisper.lock().await.ensure_started_for(&model).await;
                                        });
                                    }
                                    live_turn.person_begins();
                                    live_turn.next_sentence();
                                    last_early_local_cmd = None;
                                    read_ahead = None;
                                    person_bg.early.take();
                                    last_live_frame = None;
                                    match MicCapture::start(
                                        16_000,
                                        use_live,
                                        emit_early,
                                        pref,
                                        level_bg.clone(),
                                        active_player.as_ref().map(AudioPlayer::playback_peak),
                                        mic_tx.clone(),
                                    ) {
                                        Ok(mic) => {
                                            active_mic = Some(mic);
                                            mic_test = test;
                                            emit(UiEvent::MicState(true));
                                            let label = match c.speech_mode {
                                                SpeechMode::GeminiLive => t("Gemini Live listening…", "Gemini Live lyssnar…"),
                                                SpeechMode::GeminiStt => t("Listening (Gemini STT)…", "Lyssnar (Gemini STT)…"),
                                                SpeechMode::LocalWhisper => t("Listening (local Whisper)…", "Lyssnar (lokal Whisper)…"),
                                            };
                                            emit(UiEvent::Status {
                                                text: label.into(),
                                                wave: WaveMode::Listening,
                                            });
                                        }
                                        Err(e) => {
                                            active_live_tx = None;
                                            active_player = None;
                                            emit(if test { UiEvent::Heard(Err(e)) } else { UiEvent::Error(e) });
                                            emit(UiEvent::MicState(false));
                                        }
                                    }
                                }
                            }
                            AppCommand::Continue(request) => {
                                end_stopped_task(&mut active_task, &cancel_bg).await;
                                if active_task.as_ref().is_some_and(|task| task.running.load(Ordering::SeqCst)) {
                                    continue;
                                }
                                cancel_bg.store(false, Ordering::SeqCst);
                                active_task = Some(spawn_prompt_task(
                                    continue_text(&request),
                                    Start::GoesOn(request),
                                    &cfg,
                                    &http,
                                    &uia,
                                    &history,
                                    &workflows,
                                    &numbers,
                                    &overlay,
                                    &target_bg,
                                    &cancel_bg,
                                    &ui_tx,
                                    &repaint,
                                    &working,
                                    &person_bg,
                                ));
                            }
                            AppCommand::SendPrompt(prompt) => {
                                let trimmed = prompt.trim().to_string();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if glide_core::commands::spoken_stop(&trimmed) {
                                    cancel_bg.store(true, Ordering::SeqCst);
                                    if let Some(ref t) = active_task {
                                        t.steer_notify.notify_waiters();
                                    }
                                    overlay.clear();
                                    hide_numbers(&numbers, &overlay, &ui_tx, &repaint).await;
                                    emit(UiEvent::Status { text: t("Stopped.", "Stoppat.").into(), wave: WaveMode::Idle });
                                    continue;
                                }

                                // In Gemini Live mode, forward typed instructions seamlessly into the live session!
                                if let Some(ltx) = active_live_tx.as_ref().filter(|_| live_takes_text) {
                                    person_bg.new_words.store(false, Ordering::SeqCst);
                                    let _ = ltx.send(LiveClientInput::Text(trimmed));
                                    emit(UiEvent::Status { text: t("Sent to Gemini Live…", "Skickat till Gemini Live…").into(), wave: WaveMode::Thinking });
                                    continue;
                                }

                                // What is written has nothing to do with a half-said sentence.
                                person_bg.early.take();
                                end_stopped_task(&mut active_task, &cancel_bg).await;
                                // Mid-task steering: if a task is already running, steer it instead of spawning a competing task!
                                if let Some(ref task) = active_task {
                                    if task.running.load(Ordering::SeqCst) {
                                        person_bg.new_words.store(true, Ordering::SeqCst);
                                        let _ = task.steer_tx.send(trimmed);
                                        task.steer_notify.notify_waiters();
                                        emit(UiEvent::Status { text: t("Steering active task…", "Ändrar uppgiften…").into(), wave: WaveMode::Thinking });
                                        continue;
                                    }
                                }

                                cancel_bg.store(false, Ordering::SeqCst);
                                active_task = Some(spawn_prompt_task(
                                    trimmed,
                                    Start::New,
                                    &cfg,
                                    &http,
                                    &uia,
                                    &history,
                                    &workflows,
                                    &numbers,
                                    &overlay,
                                    &target_bg,
                                    &cancel_bg,
                                    &ui_tx,
                                    &repaint,
                                    &working,
                                    &person_bg,
                                ));
                            }
                        }
                    }

                    Some(mic_ev) = mic_rx.recv() => {
                        match mic_ev {
                            MicEvent::LivePcm16(pcm) => {
                                if let Some(ref ltx) = active_live_tx {
                                    let _ = ltx.send(LiveClientInput::AudioPcm16k(pcm));
                                }
                            }
                            MicEvent::LiveSentenceEnd => live_turn.next_sentence(),
                            MicEvent::PartialWav { wav, .. } if active_live_tx.is_some() => {
                                if !live_turn.may_listen()
                                    || wav.len() > LiveTurn::START_BYTES
                                    || live_reading.swap(true, Ordering::SeqCst)
                                {
                                    continue;
                                }
                                // Apart from this loop, which has to keep the sound going to Google.
                                let c = cfg.lock().await.clone();
                                let (whisper, reading) = (whisper.clone(), live_reading.clone());
                                let (tell, sentence) = (live_app_tx.clone(), live_turn.sentence);
                                tokio::spawn(async move {
                                    let lang = early_language(&c);
                                    let heard = whisper
                                        .lock()
                                        .await
                                        .transcribe(wav, lang, &c.whisper_model, early_hint(lang))
                                        .await;
                                    reading.store(false, Ordering::SeqCst);
                                    // Without Whisper, the live AI does it all by itself.
                                    let app = heard.ok().and_then(|words| {
                                        app_for_live(&words, c.language.code(), c.allow_all)
                                    });
                                    if let Some(app) = app {
                                        let _ = tell.send((sentence, app));
                                    }
                                });
                            }
                            MicEvent::PartialWav { wav, paused } => {
                                read_ahead = None;
                                let c = cfg.lock().await.clone();
                                if c.speech_mode != SpeechMode::LocalWhisper
                                    || !c.act_while_speaking
                                    // The start of this sentence is taken care of.
                                    || last_early_local_cmd.is_some()
                                    // More of it is here, so don't let the end wait.
                                    || !mic_rx.is_empty()
                                {
                                    continue;
                                }
                                let lang = c.language.code().to_string();
                                let mut reader = whisper.lock().await;
                                if paused && time_to_read_ahead(whisper_takes) {
                                    // Waits for its turn, after the reading below.
                                    let (whisper, wav) = (whisper.clone(), wav.clone());
                                    let (lang, model) = (lang.clone(), c.whisper_model.clone());
                                    read_ahead = Some(tokio::spawn(async move {
                                        whisper.lock().await.transcribe(wav, &lang, &model, "").await
                                    }));
                                }
                                let began = std::time::Instant::now();
                                let heard = reader
                                    .transcribe(wav, early_language(&c), &c.whisper_model, early_hint(early_language(&c)))
                                    .await;
                                drop(reader);
                                whisper_takes = began.elapsed();
                                if let Ok(text) = heard {
                                    let clean = text.trim();
                                    if clean.is_empty() || clean.starts_with('[') || clean.starts_with('(') {
                                        continue;
                                    }
                                    if glide_core::commands::spoken_stop(clean) {
                                        cancel_bg.store(true, Ordering::SeqCst);
                                        if let Some(ref t) = active_task {
                                            t.steer_notify.notify_waiters();
                                        }
                                        overlay.clear();
                                        emit(UiEvent::Status { text: t("Stopped.", "Stoppat.").into(), wave: WaveMode::Idle });
                                        continue;
                                    }
                                    // One task at a time (RUN-3). The whole sentence steers it instead.
                                    if active_task.as_ref().is_some_and(|t| t.running.load(Ordering::SeqCst)) {
                                        continue;
                                    }
                                    // Only built-in commands that never need a question, and
                                    // only one for each sentence. No AI is asked before it ends.
                                    let mut part = early_words(clean, paused, &lang, c.allow_all);
                                    if let Some(local_step) = part.as_deref().and_then(|part| {
                                        glide_core::commands::parse_local_with_options(part, &lang, c.allow_all)
                                    }) {
                                        let mut step = step_out_to_step(local_step);
                                        if step.action == "open" {
                                            let app = glide_core::commands::heard_app(step.text.as_deref().unwrap_or(""));
                                            part = Some(format!("open {app}"));
                                            step.text = Some(app);
                                        }
                                        let words = step.text.as_deref().unwrap_or("");
                                        if step.action != "open" || can_open(words, c.allow_all) {
                                            last_early_local_cmd = Some(format!("{}:{words}", step.action));
                                            cancel_bg.store(false, Ordering::SeqCst);
                                            person_bg.early.begin();
                                            active_task = Some(spawn_prompt_task(
                                                part.unwrap_or_default(),
                                                Start::Early,
                                                &cfg,
                                                &http,
                                                &uia,
                                                &history,
                                                &workflows,
                                                &numbers,
                                                &overlay,
                                                &target_bg,
                                                &cancel_bg,
                                                &ui_tx,
                                                &repaint,
                                                &working,
                                                &person_bg,
                                            ));
                                        }
                                    }
                                }
                            }
                            MicEvent::UtteranceWav { wav, .. } if mic_test => {
                                if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                while mic_rx.try_recv().is_ok() {}
                                mic_test = false;
                                level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                emit(UiEvent::MicState(false));
                                emit(UiEvent::Status { text: t("Transcribing locally…", "Gör tal till text…").into(), wave: WaveMode::Thinking });
                                let c = cfg.lock().await.clone();
                                let heard = whisper
                                    .lock()
                                    .await
                                    .transcribe(wav, c.language.code(), &c.whisper_model, "")
                                    .await;
                                emit(UiEvent::Heard(heard));
                                emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
                            }
                            MicEvent::UtteranceWav { wav, had_pause } => {
                                let ahead = read_ahead.take().filter(|_| had_pause);
                                let c = cfg.lock().await.clone();
                                let lang = c.language.code().to_string();
                                let stopped_before = cancel_bg.load(Ordering::SeqCst);
                                let res = match c.speech_mode {
                                    SpeechMode::GeminiStt => {
                                        emit(UiEvent::Status {
                                            text: t("Transcribing (Gemini STT)…", "Gör tal till text (Gemini)…").into(),
                                            wave: WaveMode::Thinking,
                                        });
                                        match c.api_key(Provider::Gemini) {
                                            Some(key) => {
                                                crate::providers::transcribe_with_gemini(
                                                    &http,
                                                    &key,
                                                    &c.gemini_stt_model,
                                                    wav,
                                                    &lang,
                                                )
                                                .await
                                            }
                                            None => Err(
                                                c.missing_key_message(Provider::Gemini, t("Settings → Voice", "Inställningar → Röst")),
                                            ),
                                        }
                                    }
                                    _ => {
                                        emit(UiEvent::Status {
                                            text: t("Transcribing locally…", "Gör tal till text…").into(),
                                            wave: WaveMode::Thinking,
                                        });
                                        let known = match ahead {
                                            Some(reading) => reading.await.ok().and_then(Result::ok),
                                            None => None,
                                        };
                                        match known {
                                            Some(words) => Ok(words),
                                            None => whisper
                                                .lock()
                                                .await
                                                .transcribe(wav, &lang, &c.whisper_model, "")
                                                .await,
                                        }
                                    }
                                };
                                let prior_early = last_early_local_cmd.take();
                                // Stop was pressed while the words were being written down.
                                if !stopped_before && cancel_bg.load(Ordering::SeqCst) {
                                    continue;
                                }
                                match res {
                                    Ok(text) => {
                                        let clean = text.trim();
                                        if !clean.is_empty() && !clean.starts_with('[') && !clean.starts_with('(') {
                                            if glide_core::commands::spoken_stop(clean) {
                                                cancel_bg.store(true, Ordering::SeqCst);
                                                if let Some(ref t) = active_task {
                                                    t.steer_notify.notify_waiters();
                                                }
                                                overlay.clear();
                                                emit(UiEvent::Status { text: t("Stopped.", "Stoppat.").into(), wave: WaveMode::Idle });
                                            } else {
                                                // Skip duplicate execution if this exact local command already ran mid-sentence
                                                if let (Some(prev), Some(local_step)) = (
                                                    prior_early.as_deref(),
                                                    glide_core::commands::parse_local_with_options(clean, &lang, c.allow_all),
                                                ) {
                                                    let step = step_out_to_step(local_step);
                                                    let key = format!("{}:{}", step.action, step.text.as_deref().unwrap_or(""));
                                                    if key == prev {
                                                        person_bg.early.take();
                                                        emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
                                                        continue;
                                                    }
                                                }
                                                if glide_core::workflow::only_by_typing(clean) {
                                                    emit(UiEvent::Error(t("Type that in the bar. Workflows are only saved and deleted by typing.", "Skriv det i rutan. Arbetsflöden sparas och tas bara bort genom att skriva.").into()));
                                                    emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
                                                    continue;
                                                }
                                                end_stopped_task(&mut active_task, &cancel_bg).await;
                                                // Mid-task steering by voice too!
                                                if let Some(ref task) = active_task {
                                                    if task.running.load(Ordering::SeqCst) {
                                                        person_bg.new_words.store(true, Ordering::SeqCst);
                                                        let _ = task.steer_tx.send(clean.to_string());
                                                        task.steer_notify.notify_waiters();
                                                        emit(UiEvent::Status { text: t("Steering active task…", "Ändrar uppgiften…").into(), wave: WaveMode::Thinking });
                                                        continue;
                                                    }
                                                }
                                                cancel_bg.store(false, Ordering::SeqCst);
                                                active_task = Some(spawn_prompt_task(
                                                    clean.to_string(),
                                                    Start::New,
                                                    &cfg,
                                                    &http,
                                                    &uia,
                                                    &history,
                                                    &workflows,
                                                    &numbers,
                                                    &overlay,
                                                    &target_bg,
                                                    &cancel_bg,
                                                    &ui_tx,
                                                    &repaint,
                                                    &working,
                                                    &person_bg,
                                                ));
                                            }
                                        } else {
                                            let idle_lbl = if c.speech_mode == SpeechMode::GeminiStt {
                                                t("Listening (Gemini STT)…", "Lyssnar (Gemini STT)…")
                                            } else {
                                                t("Listening (local Whisper)…", "Lyssnar (lokal Whisper)…")
                                            };
                                            emit(UiEvent::Status { text: idle_lbl.into(), wave: WaveMode::Listening });
                                        }
                                    }
                                    Err(e) => {
                                        emit(UiEvent::Error(e));
                                        emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
                                    }
                                }
                            }
                        }
                    }

                    Some((sentence, app)) = live_app_rx.recv() => {
                        // One at a time (RUN-3), and never after Stop.
                        let busy = active_task.as_ref().is_some_and(|t| t.running.load(Ordering::SeqCst))
                            || live_opening.as_ref().is_some_and(|t| !t.is_finished());
                        if active_live_tx.is_some()
                            && live_turn.may_open(sentence)
                            && !busy
                            && !cancel_bg.load(Ordering::SeqCst)
                        {
                            live_turn.acted = true;
                            live_opening = Some(open_early(
                                app, &cfg, &uia, &overlay, &target_bg, &cancel_bg, &ui_tx, &repaint, &person_bg,
                            ));
                        }
                    }

                    Some(live_ev) = live_ev_rx.recv() => {
                        match live_ev {
                            LiveServerEvent::Ready => {
                                emit(UiEvent::Status { text: t("Gemini Live connected", "Gemini Live är ansluten").into(), wave: WaveMode::Listening });
                            }
                            LiveServerEvent::TurnOver => live_turn.ai_pauses(),
                            LiveServerEvent::AudioPcm24k(pcm) => {
                                live_turn.ai_talks();
                                if let Some(ref p) = active_player {
                                    p.push_pcm16(&pcm, 24_000);
                                }
                                // The duplex model streams the pauses between words too.
                                if glide_core::audio::is_loud(&pcm) {
                                    emit(UiEvent::Status { text: t("Speaking…", "Pratar…").into(), wave: WaveMode::Speaking });
                                }
                            }
                            LiveServerEvent::InputTranscript(heard) => {
                                // Google sends this when the sentence is over.
                                live_turn.next_sentence();
                                let short = glide_core::approval::visible(heard.trim());
                                if !short.is_empty() {
                                    emit(UiEvent::Status {
                                        text: tf!("Heard: {short}", "Hörde: {short}"),
                                        wave: WaveMode::Listening,
                                    });
                                }
                            }
                            LiveServerEvent::TextDelta(t) => {
                                emit(UiEvent::ReplyDelta(t));
                            }
                            LiveServerEvent::Interrupted => {
                                live_turn.person_begins();
                                if let Some(ref p) = active_player {
                                    p.interrupt();
                                }
                                emit(UiEvent::Status { text: t("Listening…", "Lyssnar…").into(), wave: WaveMode::Listening });
                            }
                            LiveServerEvent::ToolCall { id, steps } => {
                                live_turn.ai_asks_for_steps();
                                // What was opened early has to be there first (RUN-3).
                                if let Some(opening) = live_opening.take() { let _ = opening.await; }
                                let c = cfg.lock().await.clone();
                                let result = match steps {
                                    Ok(steps) => execute_validated_batch(
                                        steps,
                                        &c,
                                        BatchOrigin::Model,
                                        &[],
                                        &uia,
                                        &overlay,
                                        &target_bg,
                                        &cancel_bg,
                                        &ui_tx,
                                        &repaint,
                                        &person_bg,
                                    ).await,
                                    Err(why) => Err(why),
                                };
                                let res_str = match result {
                                    Ok(outcome) => {
                                        if let Some(scr) = outcome.active_screen {
                                            cfg.lock().await.screen_index = scr;
                                        }
                                        outcome.summary
                                    }
                                    Err(e) => format!("Blocked: {e}"),
                                };
                                if let Some(ref ltx) = active_live_tx {
                                    let _ = ltx.send(LiveClientInput::ToolResponse { id, result: res_str });
                                }
                            }
                            LiveServerEvent::Closed(msg) => {
                                active_live_tx = None;
                                if let Some(m) = active_mic.take() { m.stop_and_flush(); }
                                active_player = None;
                                level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                emit(UiEvent::MicState(false));
                                // The session ended without the person asking, so say why.
                                emit(UiEvent::Error(msg));
                                emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
                            }
                        }
                    }

                    _ = live_video_tick.tick(), if active_live_tx.is_some() => {
                        let c = cfg.lock().await.clone();
                        let mons = glide_core::system::enum_monitors();
                        let mon = mons.get(c.screen_index).copied().unwrap_or(mons[0]);
                        if let Ok(b64) = glide_core::system::capture_monitor_jpeg_raw_b64(mon, 60) {
                            // Adaptive frame-diff skip: avoid re-sending identical frames at higher FPS
                            if last_live_frame.as_deref() != Some(b64.as_str()) {
                                if let Some(ref ltx) = active_live_tx {
                                    let _ = ltx.send(LiveClientInput::VideoJpegB64(b64.clone()));
                                }
                                last_live_frame = Some(b64);
                            }
                        }
                    }
                }
            }
        });
    });

    RuntimeHandle {
        cmd_tx,
        cancel_flag,
        audio_level,
        last_target_hwnd,
        person,
    }
}

/// Handle for the single active desktop task, supporting mid-task steering & instant cancellation.
struct ActiveTaskHandle {
    running: Arc<AtomicBool>,
    steer_tx: mpsc::UnboundedSender<String>,
    steer_notify: Arc<tokio::sync::Notify>,
    join: tokio::task::JoinHandle<()>,
}

struct RunningGuard(Arc<AtomicBool>, Arc<Working>);
impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
        self.1.tasks.fetch_sub(1, Ordering::SeqCst);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_prompt_task(
    prompt: String,
    start: Start,
    cfg: &Arc<Mutex<AppConfig>>,
    http: &reqwest::Client,
    uia: &Arc<Mutex<UiaClient>>,
    history: &Arc<Mutex<Vec<ChatMessage>>>,
    workflows: &Arc<Mutex<WorkflowStore>>,
    numbers: &Arc<Mutex<NumberOverlayState>>,
    overlay: &OverlayHandle,
    last_target: &Arc<AtomicU64>,
    cancel: &Arc<AtomicBool>,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
    working: &Arc<Working>,
    person: &Arc<Person>,
) -> ActiveTaskHandle {
    person.new_words.store(false, Ordering::SeqCst);
    person.acted.store(matches!(start, Start::GoesOn(_)), Ordering::SeqCst);
    let person = person.clone();
    let running = Arc::new(AtomicBool::new(true));
    let (steer_tx, mut steer_rx) = mpsc::unbounded_channel::<String>();
    let steer_notify = Arc::new(tokio::sync::Notify::new());

    let running_bg = running.clone();
    let notify_bg = steer_notify.clone();
    let cfg_c = cfg.clone();
    let http_c = http.clone();
    let uia_c = uia.clone();
    let hist_c = history.clone();
    let wf_c = workflows.clone();
    let num_c = numbers.clone();
    let ov_c = overlay.clone();
    let tgt_c = last_target.clone();
    let cancel_c = cancel.clone();
    let ui_c = ui_tx.clone();
    let rp = repaint.clone();
    working.tasks.fetch_add(1, Ordering::SeqCst);
    let guard = RunningGuard(running_bg, working.clone());
    let join = tokio::spawn(async move {
        let _guard = guard;
        let (mut prompt, mut start) = (prompt, start);
        loop {
            handle_user_prompt(
                prompt, start, &mut steer_rx, notify_bg.clone(), cfg_c.clone(),
                http_c.clone(), uia_c.clone(), hist_c.clone(), wf_c.clone(), num_c.clone(),
                ov_c.clone(), tgt_c.clone(), cancel_c.clone(), ui_c.clone(), rp.clone(),
                person.clone(),
            )
            .await;
            if cancel_c.load(Ordering::SeqCst) {
                break;
            }
            // What was said as the task ended is a request of its own.
            let Some(words) = words_on_the_way(&person, &mut steer_rx).await else {
                break;
            };
            person.acted.store(false, Ordering::SeqCst);
            (prompt, start) = (words, Start::New);
        }
    });
    ActiveTaskHandle {
        running,
        steer_tx,
        steer_notify,
        join,
    }
}

/// Restore focus to the user's last active non-Glide window before sending input or inspecting UIA.
async fn restore_target_focus(last_target: &Arc<AtomicU64>) {
    let hwnd = last_target.load(Ordering::Relaxed);
    if hwnd != 0 && glide_core::system::active_window() != hwnd
        && glide_core::system::focus_window(hwnd) {
            tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        }
}

async fn hide_numbers(
    numbers: &Arc<Mutex<NumberOverlayState>>,
    overlay: &OverlayHandle,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) {
    {
        let mut st = numbers.lock().await;
        st.active = false;
        st.targets.clear();
        st.mon = None;
    }
    overlay.clear();
    let _ = ui_tx.send(UiEvent::NumbersActive(0));
    (repaint)();
}

async fn show_numbers(
    cfg: &AppConfig,
    uia: &Arc<Mutex<UiaClient>>,
    numbers: &Arc<Mutex<NumberOverlayState>>,
    overlay: &OverlayHandle,
    last_target: &Arc<AtomicU64>,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) -> Result<String, String> {
    restore_target_focus(last_target).await;
    let mons = glide_core::system::enum_monitors();
    let mon = mons.get(cfg.screen_index).copied().unwrap_or(mons[0]);

    let (_, items) = uia.lock().await.list_controls(mon).await?;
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
    let window = last_target.load(Ordering::Relaxed);
    let shown = std::time::Instant::now();
    {
        let mut st = numbers.lock().await;
        st.active = true;
        st.targets = targets;
        st.mon = Some(mon);
        st.window = window;
        st.shown = Some(shown);
    }
    overlay.show(mon, badges, Vec::new(), false);
    let _ = ui_tx.send(UiEvent::NumbersActive(count));
    (repaint)();
    // Take them away when their time is up or another window comes forward.
    let (numbers, overlay, last_target) = (numbers.clone(), overlay.clone(), last_target.clone());
    let (ui_tx, repaint) = (ui_tx.clone(), repaint.clone());
    tokio::spawn(async move {
        while numbers_hold(shown.elapsed(), window, last_target.load(Ordering::Relaxed)) {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        let same = {
            let st = numbers.lock().await;
            st.active && st.shown == Some(shown)
        };
        if same {
            hide_numbers(&numbers, &overlay, &ui_tx, &repaint).await;
        }
    });
    Ok(tf!("Showing {count} numbered controls. Say or type “click <n>” / “klicka <n>”.", "Visar {count} nummer. Säg eller skriv till exempel ”klicka 3”."))
}

#[allow(clippy::too_many_arguments)]
async fn handle_user_prompt(
    prompt: String,
    start: Start,
    steer_rx: &mut mpsc::UnboundedReceiver<String>,
    steer_notify: Arc<tokio::sync::Notify>,
    cfg_arc: Arc<Mutex<AppConfig>>,
    http: reqwest::Client,
    uia: Arc<Mutex<UiaClient>>,
    history_arc: Arc<Mutex<Vec<ChatMessage>>>,
    workflows_arc: Arc<Mutex<WorkflowStore>>,
    numbers_arc: Arc<Mutex<NumberOverlayState>>,
    overlay: OverlayHandle,
    last_target: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    ui_tx: std::sync::mpsc::Sender<UiEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    person: Arc<Person>,
) {
    let emit = |ev: UiEvent| {
        let _ = ui_tx.send(ev);
        (repaint)();
    };
    let is_early = matches!(start, Start::Early);
    let already_done = if is_early { None } else { person.early.take() };
    if already_done.is_some() {
        person.acted.store(true, Ordering::SeqCst);
    }
    let request = match start {
        Start::GoesOn(words) => words,
        Start::New | Start::Early => prompt.clone(),
    };
    // Offer to go on, or to try again when nothing has been done yet.
    let unfinished = || {
        emit(UiEvent::Unfinished {
            request: request.clone(),
            begun: person.acted.load(Ordering::SeqCst),
        });
    };

    let mut cfg = cfg_arc.lock().await.clone();
    emit(UiEvent::ReplyReset);
    overlay.clear_drawing(None);

    // 1. Built-in self-check command (local)
    let lower = prompt.trim().to_lowercase();
    if matches!(
        lower.as_str(),
        "check my computer" | "kolla min dator" | "diagnostics" | "status"
    ) {
        let report = run_diagnostics(&cfg_arc, &uia).await;
        emit(UiEvent::ReplyComplete(report));
        emit(UiEvent::Status {
            text: t("Ready", "Redo").into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    // 2. Numbered UIA control commands ("visa nummer" / "show numbers" / "klicka 7" / "hide numbers")
    let numbers_active = numbers_arc.lock().await.active;
    if let Some(num_cmd) =
        glide_core::numbers_cmd::number_command(&prompt, numbers_active, cfg.language.code())
    {
        match num_cmd {
            NumberCmd::Show => {
                match show_numbers(&cfg, &uia, &numbers_arc, &overlay, &last_target, &ui_tx, &repaint).await {
                    Ok(msg) => emit(UiEvent::ReplyComplete(msg)),
                    Err(e) => emit(UiEvent::Error(e)),
                }
            }
            NumberCmd::Hide => {
                hide_numbers(&numbers_arc, &overlay, &ui_tx, &repaint).await;
                emit(UiEvent::ReplyComplete(t("Hid numbered controls.", "Numren är borta.").into()));
            }
            NumberCmd::Index(idx) => {
                let target_opt = {
                    let st = numbers_arc.lock().await;
                    let hold = st.shown.is_some_and(|at| {
                        numbers_hold(at.elapsed(), st.window, last_target.load(Ordering::Relaxed))
                    });
                    if st.active && hold && idx >= 1 && (idx as usize) <= st.targets.len() {
                        Some((st.targets[(idx - 1) as usize].clone(), st.mon))
                    } else {
                        None
                    }
                };
                hide_numbers(&numbers_arc, &overlay, &ui_tx, &repaint).await;
                if let Some((ctrl, mon_opt)) = target_opt {
                    let step = Step {
                        action: "click".into(),
                        x: Some(ctrl.x.clamp(0.0, 1000.0)),
                        y: Some(ctrl.y.clamp(0.0, 1000.0)),
                        effect: Some("none".into()),
                        reason: Some(format!("Click #{idx} ({})", ctrl.name)),
                        ..Default::default()
                    };
                    let mut cfg_click = cfg.clone();
                    if let Some(m) = mon_opt {
                        cfg_click.screen_index = m.index;
                    }
                    match execute_validated_batch(
                        vec![step],
                        &cfg_click,
                        BatchOrigin::NumberedClick,
                        &[],
                        &uia,
                        &overlay,
                        &last_target,
                        &cancel,
                        &ui_tx,
                        &repaint,
                        &person,
                    )
                    .await
                    {
                        Ok(outcome) => emit(UiEvent::ReplyComplete(tf!(
                            "Clicked #{idx} ({}) — {}", "Klickade på {idx} ({}) – {}",
                            if ctrl.name.is_empty() { &ctrl.role } else { &ctrl.name },
                            outcome.summary
                        ))),
                        Err(e) => emit(UiEvent::Error(e)),
                    }
                } else {
                    emit(UiEvent::Error(
                        t("Say “show numbers” / “visa nummer” first, then pick a visible number.", "Säg ”visa nummer” först och välj sedan ett nummer som syns.")
                            .to_string(),
                    ));
                }
            }
        }
        emit(UiEvent::Status {
            text: t("Ready", "Redo").into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    // 3. Local workflow management (local)
    if glide_core::workflow::is_workflow(&prompt) {
        let res = handle_workflow_command(
            &prompt,
            &workflows_arc,
            &cfg,
            &uia,
            &overlay,
            &last_target,
            &cancel,
            &ui_tx,
            &repaint,
            &person,
        )
        .await;
        match res {
            Ok(msg) => emit(UiEvent::ReplyComplete(msg)),
            Err(e) => emit(UiEvent::Error(e)),
        }
        emit(UiEvent::Status {
            text: t("Ready", "Redo").into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    // 4. Local fast-path commands (EN & SV) — ZERO model/network calls!
    if let Some(local_step) =
        glide_core::commands::parse_local_with_options(&prompt, cfg.language.code(), cfg.allow_all)
    {
        let step = step_out_to_step(local_step);
        if step.action == "record" {
            emit(UiEvent::Error(no_recording().into()));
            emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });
            return;
        }
        match execute_validated_batch(
            vec![step],
            &cfg,
            BatchOrigin::LocalCommand,
            &[],
            &uia,
            &overlay,
            &last_target,
            &cancel,
            &ui_tx,
            &repaint,
            &person,
        )
        .await
        {
            Ok(outcome) => {
                let mons = glide_core::system::enum_monitors();
                let mut c = cfg_arc.lock().await;
                let idx = outcome
                    .active_screen
                    .unwrap_or(c.screen_index)
                    .min(mons.len().saturating_sub(1));
                c.screen_index = idx;
                emit(UiEvent::MonitorsUpdated(mons, idx));
                if is_early {
                    person.early.done(&outcome.summary);
                }
                emit(UiEvent::ReplyComplete(outcome.summary));
            }
            Err(e) => {
                emit(UiEvent::Error(e));
                // The rest of an early part is on its way.
                if !cancel.load(Ordering::SeqCst) && !is_early {
                    unfinished();
                }
            }
        }
        emit(UiEvent::Status {
            text: t("Ready", "Redo").into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    // 5. AI Desktop Agent loop (RUN-5)
    if let Some(old) = &cfg.old_ai {
        emit(UiEvent::Error(tf!(
            "Glide can’t use {old} any more. Choose an AI in Settings → Your AI.", "Glide kan inte använda {old} längre. Välj en AI i Inställningar → Din AI."
        )));
        emit(UiEvent::Status {
            text: t("Ready", "Redo").into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    let follow_up_only = glide_core::conversation::is_conversation_followup(&prompt);
    if !cfg.allow_all {
        // Starts the helper while the AI thinks, so the first check needn't wait for it.
        let uia = uia.clone();
        let mon = glide_core::system::enum_monitors()[0];
        tokio::spawn(async move { uia.lock().await.focus_snapshot(mon).await.map(drop) });
    }

    let mut turn = 0usize;
    // Words that came just as the AI thought it was finished.
    let mut late_words: Vec<String> = Vec::new();
    while turn < MAX_ROUNDS {
        if cancel.load(Ordering::SeqCst) {
            overlay.clear();
            emit(UiEvent::Status {
                text: t("Stopped.", "Stoppat.").into(),
                wave: WaveMode::Idle,
            });
            return;
        }
        // Refresh live steering updates queued while the previous batch ran
        let mut pending_steers = std::mem::take(&mut late_words);
        pending_steers.extend(words_on_the_way(&person, steer_rx).await);
        turn += 1;

        let mons = glide_core::system::enum_monitors();
        let mon = mons.get(cfg.screen_index).copied().unwrap_or(mons[0]);

        let screenshot = if needs_picture(follow_up_only, turn) {
            glide_core::system::capture_monitor_jpeg(mon, 74).ok()
        } else {
            None
        };

        // Attach single-use UIA control refs when opted in (`share_controls`) or `allow_all` is enabled.
        let bound_refs: Vec<BoundControlRef> = if (cfg.share_controls || cfg.allow_all)
            && screenshot.is_some()
        {
            restore_target_focus(&last_target).await;
            build_bound_control_refs(&uia, mon, 48).await
        } else {
            Vec::new()
        };
        let grid = grid_for(&cfg, screenshot.as_deref());
        let controls_block = format_control_refs_for_prompt(&bound_refs, grid);

        let user_msg = if turn == 1 && pending_steers.is_empty() {
            let mut text = after_early_part(&prompt, already_done.as_deref());
            if !controls_block.is_empty() {
                text.push_str("\n\n");
                text.push_str(&controls_block);
            }
            ChatMessage {
                role: "user".into(),
                text,
                image_data_url: screenshot,
            }
        } else if !pending_steers.is_empty() {
            let joined = pending_steers.join(" | ");
            let mut text = format!(
                "USER STEERING UPDATE mid-task: {joined}\nAdjust your plan immediately using this latest screen."
            );
            if !controls_block.is_empty() {
                text.push_str("\n\n");
                text.push_str(&controls_block);
            }
            ChatMessage {
                role: "user".into(),
                text,
                image_data_url: screenshot,
            }
        } else {
            let mut text = if overlay.drawing_is_up(None) {
                "Your drawing is on the person's screen, but it never shows in this picture. Continue if needed, or explain what it shows in a sentence or two."
            } else {
                "Here is the updated screen after the previous desktop step. Continue if needed, or reply concisely that it is done."
            }
            .to_string();
            if !controls_block.is_empty() {
                text.push_str("\n\n");
                text.push_str(&controls_block);
            }
            ChatMessage {
                role: "user".into(),
                text,
                image_data_url: screenshot,
            }
        };

        let snapshot_hist = {
            let mut h = history_arc.lock().await;
            h.push(user_msg);
            if h.len() > 10 {
                let drain = h.len() - 10;
                h.drain(..drain);
            }
            let len = h.len();
            for (i, m) in h.iter_mut().enumerate() {
                if i + 1 < len {
                    m.image_data_url = None;
                }
            }
            h.clone()
        };

        emit(UiEvent::Status {
            text: tf!("Thinking ({})…", "Tänker ({})…", cfg.provider.label()),
            wave: WaveMode::Thinking,
        });

        let sys_prompt = build_system_prompt(
            &cfg,
            &format!("Screen {} ({}×{})", mon.index + 1, mon.width, mon.height),
            grid,
        );

        let ui_stream = ui_tx.clone();
        let rp_stream = repaint.clone();
        let result = tokio::select! {
            res = call_provider(
                &http,
                &cfg,
                &sys_prompt,
                &snapshot_hist,
                move |delta| {
                    let _ = ui_stream.send(UiEvent::ReplyDelta(delta.to_string()));
                    (rp_stream)();
                },
            ) => Some(res),
            _ = steer_notify.notified() => None,
            _ = until_cancelled(&cancel) => None,
        };

        let Some(result) = result else {
            if cancel.load(Ordering::SeqCst) {
                overlay.clear();
                emit(UiEvent::Status {
                    text: t("Stopped.", "Stoppat.").into(),
                    wave: WaveMode::Idle,
                });
                return;
            }
            // Interrupted by mid-task steering! Replan immediately on next iteration with fresh screen.
            emit(UiEvent::ReplyReset);
            emit(UiEvent::Status {
                text: t("Updating plan…", "Ändrar planen…").into(),
                wave: WaveMode::Thinking,
            });
            continue;
        };

        let out = match result {
            Ok(o) => o,
            Err(e) => {
                overlay.clear();
                emit(UiEvent::Error(e));
                unfinished();
                emit(UiEvent::Status {
                    text: t("Ready", "Redo").into(),
                    wave: WaveMode::Idle,
                });
                return;
            }
        };

        if !out.text.trim().is_empty() {
            history_arc.lock().await.push(ChatMessage {
                role: "assistant".into(),
                text: out.text.clone(),
                image_data_url: None,
            });
        }

        if out.steps.is_empty() {
            late_words.extend(words_on_the_way(&person, steer_rx).await);
            if !late_words.is_empty() {
                emit(UiEvent::ReplyReset);
                continue;
            }
            if !overlay.drawing_is_up(None) {
                overlay.clear();
            }
            emit(UiEvent::ReplyComplete(out.text));
            emit(UiEvent::Status {
                text: t("Ready", "Redo").into(),
                wave: WaveMode::Idle,
            });
            return;
        }

        // Execute the model's desktop batch with full validation, UIA probing, approval, and pixel guards!
        emit(UiEvent::Status {
            text: t("Checking actions…", "Kontrollerar stegen…").into(),
            wave: WaveMode::Acting,
        });
        match execute_validated_batch(
            out.steps,
            &cfg,
            BatchOrigin::Model,
            &bound_refs,
            &uia,
            &overlay,
            &last_target,
            &cancel,
            &ui_tx,
            &repaint,
            &person,
        )
        .await
        {
            Ok(outcome) => {
                // Keep loop & shared config in sync when `switch_screen` or `open` changed the active monitor!
                if let Some(new_scr) = outcome.active_screen {
                    cfg.screen_index = new_scr;
                    cfg_arc.lock().await.screen_index = new_scr;
                }
                history_arc.lock().await.push(ChatMessage {
                    role: "assistant".into(),
                    text: format!("[Executed desktop actions: {}]", outcome.summary),
                    image_data_url: None,
                });
                // A drawing with an explanation is the whole answer.
                if outcome.only_drew && !out.text.trim().is_empty() {
                    late_words.extend(words_on_the_way(&person, steer_rx).await);
                    if late_words.is_empty() {
                        emit(UiEvent::ReplyComplete(out.text));
                        emit(UiEvent::Status {
                            text: t("Ready", "Redo").into(),
                            wave: WaveMode::Idle,
                        });
                        return;
                    }
                    emit(UiEvent::ReplyReset);
                }
                let settle_ms = if outcome.waited_for_window { 180 } else { 320 };
                tokio::time::sleep(std::time::Duration::from_millis(settle_ms)).await;
            }
            Err(e) => {
                overlay.clear();
                let stopped = cancel.load(Ordering::SeqCst);
                if !stopped {
                    emit(UiEvent::Error(e));
                    unfinished();
                }
                emit(UiEvent::Status {
                    text: if stopped { t("Stopped.", "Stoppat.") } else { t("Ready", "Redo") }.into(),
                    wave: WaveMode::Idle,
                });
                return;
            }
        }
    }

    overlay.clear();
    emit(UiEvent::Error(tf!(
        "Paused after {MAX_ROUNDS} rounds, before the AI said it was finished. Check how far it got, then press Continue.", "Pausad efter {MAX_ROUNDS} rundor, innan AI:n sa att den var klar. Se hur långt den kom och välj sedan Fortsätt."
    )));
    unfinished();
    emit(UiEvent::Status {
        text: t("Paused.", "Pausad.").into(),
        wave: WaveMode::Idle,
    });
}

/// A question about the conversation itself starts without a picture of the screen.
fn needs_picture(follow_up_only: bool, turn: usize) -> bool {
    !follow_up_only || turn > 1
}

/// How many of the AI's steps fit the picture it has seen. After an app is
/// opened or the screen is switched, a place in that picture is a guess, and
/// can't be checked before the click. Those steps wait for a new look. A
/// drawing waits after anything that can change what is on the screen.
fn steps_it_has_seen(steps: &[Step]) -> usize {
    let mut moved_on = false;
    let mut touched = false;
    for (i, s) in steps.iter().enumerate() {
        if draws(&s.action) {
            if touched {
                return i;
            }
            continue;
        }
        touched |= !matches!(s.action.as_str(), "move" | "copy_region");
        match s.action.as_str() {
            "open" | "switch_screen" => moved_on = true,
            "click" | "click_control" | "double_click" | "right_click" | "drag" if moved_on => {
                return i;
            }
            _ => {}
        }
    }
    steps.len()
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

/// Where a batch of desktop steps originated, governing approval rules (see CLAUDE.md, “Asking first”).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchOrigin {
    /// Direct built-in command typed/spoken by the user ("öppna chrome", "scrolla ner", "skriv hej").
    /// Built-in commands run without a question.
    LocalCommand,
    /// Numbered UIA badge selection ("klicka 7"). Per ASK-11: always asks at every level.
    NumberedClick,
    /// Saved workflow replay ("run workflow <name>"). Per ASK-11: sensitive steps always ask.
    Workflow,
    /// Steps proposed by an AI model. Matches `app/controls/guard.js`: `needsReview` + `asks(mode, kind)`.
    Model,
}

impl BatchOrigin {
    fn is_from_model(self) -> bool {
        matches!(self, Self::Model)
    }
}

/// Pure approval decision matching original `app/controls/guard.js` (`needsReview` + `Guard.asks`)
/// and ASK-11:
/// - `LocalCommand`: never asks (explicit user built-in command).
/// - `NumberedClick`: always asks (ASK-11).
/// - `Workflow`: asks on any reviewable step with a cost classification (even in `Never`), or on reviewable steps in `All`.
/// - `Model`: never asks on non-reviewable steps (`open`, `scroll`, `move`, `wait`, `switch_screen`, overlays, safe keys).
///   On reviewable steps: `Never` -> false, `Matters` -> `cost.is_some()`, `All` -> true.
fn step_needs_approval(
    origin: BatchOrigin,
    review_mode: ReviewMode,
    allow_all: bool,
    step: &Step,
    cost: Option<&str>,
) -> bool {
    if allow_all {
        return false;
    }
    let reviewable = glide_core::controls::needs_review(&step.action, step.text.as_deref());
    match origin {
        BatchOrigin::LocalCommand => false,
        BatchOrigin::NumberedClick => true,
        BatchOrigin::Workflow => {
            reviewable && (cost.is_some() || review_mode == ReviewMode::All)
        }
        BatchOrigin::Model => {
            if !reviewable {
                return false;
            }
            match review_mode {
                ReviewMode::Never => false,
                ReviewMode::Matters => cost.is_some(),
                ReviewMode::All => true,
            }
        }
    }
}

/// Single-use UIA control binding exposed to the AI for the current turn only.
#[derive(Debug, Clone)]
struct BoundControlRef {
    ref_id: String,
    window_id: String,
    control_id: String,
    item: UiaControlItem,
}

#[derive(Debug, Clone)]
struct BatchOutcome {
    summary: String,
    active_screen: Option<usize>,
    waited_for_window: bool,
    /// The window of the app it opened last.
    window: Option<u64>,
    /// All it did was draw, and all of the drawing is there.
    only_drew: bool,
}

fn random_ref_prefix() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(13);
    out.push('c');
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

async fn build_bound_control_refs(
    uia: &Arc<Mutex<UiaClient>>,
    mon: MonitorRect,
    limit: usize,
) -> Vec<BoundControlRef> {
    let Ok((win_id, items)) = uia.lock().await.list_controls(mon).await else {
        return Vec::new();
    };
    if win_id.is_empty() || items.is_empty() {
        return Vec::new();
    }
    let prefix = random_ref_prefix();
    items
        .into_iter()
        .filter(|c| !c.id.is_empty() && !c.name.is_empty())
        .take(limit)
        .enumerate()
        .map(|(i, item)| BoundControlRef {
            ref_id: format!("{prefix}-{}", i + 1),
            window_id: win_id.clone(),
            control_id: item.id.clone(),
            item,
        })
        .collect()
}

fn format_control_refs_for_prompt(refs: &[BoundControlRef], grid: Grid) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Interactive controls on the active window (use `click_control` with exact `ref` for reliable direct clicking):\n",
    );
    for r in refs {
        let name = glide_core::approval::visible(&r.item.name);
        let (x, y) = grid.show(r.item.x, r.item.y);
        out.push_str(&format!(
            "- {} [{}] \"{}\" @({:.0},{:.0})\n",
            r.ref_id, r.item.role, name, x, y
        ));
    }
    out
}

/// Core safety gate + UIA probe + pixel guard + Win32 executor for any batch of 1..=8 steps.
#[allow(clippy::too_many_arguments)]
async fn execute_validated_batch(
    mut steps: Vec<Step>,
    cfg: &AppConfig,
    origin: BatchOrigin,
    bound_refs: &[BoundControlRef],
    uia: &Arc<Mutex<UiaClient>>,
    overlay: &OverlayHandle,
    last_target: &Arc<AtomicU64>,
    cancel: &Arc<AtomicBool>,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
    person: &Person,
) -> Result<BatchOutcome, String> {
    let from_model = origin.is_from_model();
    let allow_all = cfg.allow_all;
    let say = |text: &str| {
        let _ = ui_tx.send(UiEvent::Status { text: text.to_string(), wave: WaveMode::Acting });
        (repaint)();
    };
    // Something the person does at once doesn't wait for them.
    let waits = matches!(origin, BatchOrigin::Model | BatchOrigin::Workflow);

    // 1. Validate the ENTIRE batch upfront before touching desktop input!
    glide_core::validate::validate_steps_with_refs(
        &mut steps,
        from_model,
        allow_all,
        !bound_refs.is_empty(),
    )
    .map_err(|e| tf!("Blocked invalid action batch: {e}", "Stoppade felaktiga steg: {e}"))?;
    let mut left_out = 0;
    if from_model && !allow_all {
        let seen = steps_it_has_seen(&steps);
        left_out = steps.len() - seen;
        steps.truncate(seen);
    }

    if waits && let_person_finish(person, cancel, say).await == Turned::NewWords {
        return Ok(BatchOutcome {
            summary: heard_you().to_string(),
            active_screen: None,
            waited_for_window: false,
            window: None,
            only_drew: false,
        });
    }

    // Restore focus to user's target window before probing UIA & taking baseline screenshot
    let needs_target_focus = steps
        .iter()
        .any(|s| !matches!(s.action.as_str(), "open" | "switch_screen" | "wait") && !draws(&s.action));
    if needs_target_focus {
        restore_target_focus(last_target).await;
    }

    let mons = glide_core::system::enum_monitors();
    let mut active_screen_idx = cfg.screen_index.min(mons.len().saturating_sub(1));
    let mut active_screen_changed: Option<usize> = None;
    let mut waited_for_window = false;
    let mut window = None;
    let mut mon = mons[active_screen_idx];

    // When opt-in `allow_all` is enabled, skip UIA probing, baseline capture, and approval prompts completely.
    let mut names: Vec<Option<String>> = Vec::new();
    let mut baseline_focus = None;
    let mut baseline_shot = None;
    let mut waited_for_approval = false;

    if !allow_all {
        // Never report Glide's own process as the target app (Wait briefly if focus is still transferring)
        let self_pid = std::process::id();
        let mut front = glide_core::system::front_app();
        if needs_target_focus && front.as_ref().is_some_and(|f| f.pid == self_pid) {
            restore_target_focus(last_target).await;
            front = glide_core::system::front_app();
        }
        let front_target = front.filter(|f| f.pid != self_pid);
        let app_id = front_target.as_ref().map(|f| f.id.as_str());
        let app_display = front_target.as_ref().map(|f| f.name.as_str());

        // Capture baseline focus snapshot & baseline screenshot for target stability checks.
        // The picture is taken while the buttons are looked up, and only a click needs it.
        let clicks = steps
            .iter()
            .any(|s| matches!(s.action.as_str(), "click" | "double_click" | "right_click"));
        let shot = clicks.then(|| {
            tokio::task::spawn_blocking(move || glide_core::system::capture_monitor_jpeg(mon, 70).ok())
        });
        let focus = uia.lock().await.focus_snapshot(mon).await;
        let mut helper_failed = focus.is_err();
        baseline_focus = focus.ok().flatten();
        let baseline_win_id = baseline_focus
            .as_ref()
            .and_then(|f| f.window.clone())
            .unwrap_or_default();

        // 2. Probe click targets with UIA + classify risk for reviewable steps (matching app/controls/guard.js)
        let mut needs_approval = false;
        let mut highest_cost: Option<&'static str> = None;
        let mut approval_items = Vec::with_capacity(steps.len());
        say(t("Checking actions…", "Kontrollerar stegen…"));

        // After an app is opened, nobody knows yet where the keys will go.
        let mut app_opened = false;
        for s in &steps {
            app_opened |= s.action == "open";
            let app_id = app_id.filter(|_| !app_opened);
            let reviewable = glide_core::controls::needs_review(&s.action, s.text.as_deref());
            let probed_item: Option<UiaControlItem> = if s.action == "click_control" {
                s.control_ref
                    .as_deref()
                    .and_then(|rf| bound_refs.iter().find(|b| b.ref_id == rf))
                    .map(|b| b.item.clone())
            } else if matches!(s.action.as_str(), "click" | "double_click" | "right_click") {
                if let (Some(x), Some(y)) = (s.x, s.y) {
                    let (px, py) = norm_to_screen_px(mon, x, y);
                    let probed = uia
                        .lock()
                        .await
                        .probe_at(&baseline_win_id, px, py, mon)
                        .await;
                    helper_failed |= probed.is_err();
                    probed.ok().flatten()
                } else {
                    None
                }
            } else {
                None
            };

            let probed_name = probed_item
                .as_ref()
                .map(|c| c.name.as_str())
                .filter(|n| !n.is_empty());

            let cost_action = if s.action == "click_control" {
                "click"
            } else {
                s.action.as_str()
            };
            let cost = if reviewable {
                glide_core::controls::classify_cost(
                    cost_action,
                    s.effect.as_deref(),
                    s.text.as_deref(),
                    probed_item.is_some(),
                    probed_name,
                    app_id,
                )
                // Glide couldn't look at the button, so it can't call it harmless.
                .or((helper_failed && s.action.contains("click") && probed_item.is_none())
                    .then_some("unknown"))
            } else {
                None
            };

            if let Some(c) = cost {
                if highest_cost.is_none_or(|prev| {
                    glide_core::controls::cost_rank(c) < glide_core::controls::cost_rank(prev)
                }) {
                    highest_cost = Some(c);
                }
            }

            if step_needs_approval(origin, cfg.review, allow_all, s, cost) {
                needs_approval = true;
            }

            let mut summary = describe_step_sanitized(s);
            if let Some(name) = probed_name {
                summary.push_str(&format!(" → “{}”", glide_core::approval::visible(name)));
            }
            names.push(probed_name.map(str::to_string));
            approval_items.push(ApprovalItem {
                summary,
                cost_tag: cost.map(str::to_string),
            });
        }

        // 3. Consent gate: pause and wait for explicit human click / Ctrl+Shift+Enter.
        // Per ASK-2 & ASK-4: 24s timeout = DENY; never show the model's own plan description.
        if needs_approval {
            if cancel.load(Ordering::SeqCst) {
                return Err(t("Stopped by user.", "Stoppat.").to_string());
            }
            waited_for_approval = true;
            if let Some(shot) = shot {
                baseline_shot = shot.await.ok().flatten();
            }
            let title = match highest_cost {
                Some("pay") => t("Approve payment action?", "Godkänn att betala?").to_string(),
                Some("delete") => t("Approve delete action?", "Godkänn att ta bort?").to_string(),
                Some("run") => t("Approve run / command action?", "Godkänn att köra ett kommando?").to_string(),
                Some("send") => t("Approve send / submit action?", "Godkänn att skicka?").to_string(),
                Some("move") => t("Approve move / rename action?", "Godkänn att flytta eller byta namn?").to_string(),
                Some("agree") => t("Approve agreement / confirmation?", "Godkänn att acceptera eller installera?").to_string(),
                Some("record") => t("Approve screen recording?", "Godkänn att spela in skärmen?").to_string(),
                _ => t("Approve desktop actions?", "Godkänn det här?").to_string(),
            };
            let reason = app_display
                .map(|a| tf!("In {}", "I {}", glide_core::approval::visible(a)))
                .unwrap_or_default();

            overlay.set_asking(true);
            let (reply_tx, reply_rx) = oneshot::channel();
            let _ = ui_tx.send(UiEvent::ApprovalNeeded(ApprovalPrompt {
                title,
                reason,
                items: approval_items,
                reply: reply_tx,
            }));
            (repaint)();

            let approved = tokio::select! {
                res = reply_rx => res.unwrap_or(false),
                _ = tokio::time::sleep(std::time::Duration::from_secs(24)) => false,
                _ = until_cancelled(cancel) => false,
            };
            overlay.set_asking(false);
            if !approved || cancel.load(Ordering::SeqCst) {
                return Err(t("Cancelled — action was not approved.", "Avbrutet. Det blev inte godkänt.").to_string());
            }

            // Return focus to the target window after clicking "Allow" in Glide
            if needs_target_focus {
                restore_target_focus(last_target).await;
            }
        }
    }

    // Show subtle beacon-teal active border around the controlled monitor while running AI steps
    if from_model {
        overlay.show(mon, Vec::new(), Vec::new(), true);
    }

    // 4. Execute each step with takeover, focus-field (`guard_key_area`), and pixel stability checks!
    glide_core::system::begin_input();
    let mut start_clicks = glide_core::system::clicks_count();
    let mut start_strokes = glide_core::system::strokes_count();
    let mut expected_hwnd = glide_core::system::active_window();
    if glide_core::system::active_window_pid() == std::process::id() {
        expected_hwnd = last_target.load(Ordering::Relaxed);
    }
    let mut heard = false;
    // An app's first window, such as a splash screen, may be replaced by its next one.
    let mut just_opened: Option<u32> = None;
    let mut done_summaries = Vec::new();
    let mut visual_annotations: Vec<OverlayAnnotation> = Vec::new();
    let mut touched_ui = false;

    let count = steps.len();
    for (i, s) in steps.iter().enumerate() {
        // Stop / Esc ALWAYS cancels immediately, even when `allow_all` is enabled!
        if cancel.load(Ordering::SeqCst) {
            overlay.clear();
            return Err(t("Stopped by user.", "Stoppat.").to_string());
        }
        let took_over = |clicks: u64, strokes: u64| {
            glide_core::system::clicks_count() > clicks
                || glide_core::system::strokes_count() > strokes
                || glide_core::system::is_user_typing()
        };
        if waits {
            let mut turned = let_person_finish(person, cancel, say).await;
            if turned == Turned::No && !allow_all && took_over(start_clicks, start_strokes) {
                // The shortcut and a click in Glide show up here just before the window tells.
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                turned = let_person_finish(person, cancel, say).await;
            }
            match turned {
                Turned::NewWords => {
                    heard = true;
                    break;
                }
                Turned::Back => (start_clicks, start_strokes) = go_back_to(expected_hwnd).await,
                Turned::No => {}
            }
        }
        let name = match (&s.control_ref, s.x, s.y) {
            (Some(id), ..) => bound_refs.iter().find(|b| &b.ref_id == id).map(|b| b.item.name.as_str()),
            (None, Some(x), Some(y)) => names
                .get(i)
                .and_then(Option::as_deref)
                .or_else(|| control_at(bound_refs, x, y)),
            _ => None,
        };
        say(&progress_text(s, name, i + 1, count));
        // A drawing touches nothing, so the person can go on as they like.
        if !allow_all && !draws(&s.action) {
            if took_over(start_clicks, start_strokes) {
                overlay.clear();
                return Err(t("Paused — you took over mouse or keyboard.", "Pausad. Du tog över musen eller tangentbordet.").to_string());
            }
            let cur_hwnd = glide_core::system::active_window();
            if just_opened.take().is_some_and(|pid| pid == glide_core::system::active_window_pid()) {
                expected_hwnd = cur_hwnd;
            }
            if expected_hwnd != 0
                && cur_hwnd != 0
                && cur_hwnd != expected_hwnd
                && !matches!(s.action.as_str(), "open" | "switch_screen")
                && !done_summaries.is_empty()
            {
                overlay.clear();
                return Err(t("Stopped — active window changed unexpectedly.", "Stoppat. Ett annat fönster kom fram.").to_string());
            }

            // Focus-field guard (`guard_key_area`) before keyboard typing/shortcuts after approval wait
            if waited_for_approval && matches!(s.action.as_str(), "type" | "press") {
                if let Some(ref seen_focus) = baseline_focus {
                    if let Ok(Some(now_focus)) = uia.lock().await.focus_snapshot(mon).await {
                        if matches!(
                            guard_key_area(seen_focus, &now_focus, touched_ui),
                            KeyAreaResult::Changed
                        ) {
                            overlay.clear();
                            return Err(
                                t("Stopped — the focused window or input field changed before typing.", "Stoppat. Fönstret eller textrutan ändrades innan Glide skrev.")
                                    .to_string(),
                            );
                        }
                    }
                }
            }

            // Pixel target stability check before clicking after an approval wait
            if waited_for_approval
                && !touched_ui
                && matches!(s.action.as_str(), "click" | "double_click" | "right_click")
            {
                if let (Some(ref old_url), Some(x), Some(y)) = (&baseline_shot, s.x, s.y) {
                    if let Ok(cur_url) = glide_core::system::capture_monitor_jpeg(mon, 70) {
                        if glide_core::imgcodec::patch_matches_data_url(
                            old_url, &cur_url, true, x, y, None,
                        ) == Some(false)
                        {
                            overlay.clear();
                            return Err(
                                t("Stopped — the click target on screen changed while waiting for approval.", "Stoppat. Det som skulle klickas på ändrades medan Glide väntade på svar.")
                                    .to_string(),
                            );
                        }
                    }
                }
            }
        }

        match s.action.as_str() {
            "open" => {
                let name = s.text.as_deref().unwrap_or("");
                let canonical = glide_core::commands::map_app_name_pub(name);
                let is_folder = matches!(
                    canonical.as_str(),
                    "desktop" | "downloads" | "documents" | "pictures" | "videos" | "files"
                );
                let self_pid = std::process::id();
                let exe_hint = glide_core::system::expected_exe_hint(&canonical).map(str::to_string);

                let mut opened: Option<(u64, u32)> = None;

                // Focus an already-running app window instead of launching a duplicate!
                let early = from_model.then(|| person.take_opened(name)).flatten().and_then(|hwnd| {
                    glide_core::system::list_windows(self_pid).into_iter().find(|w| w.hwnd == hwnd)
                });
                let focused_existing = if early.is_some() || !is_folder {
                    if let Some(existing) = early.or_else(|| {
                        glide_core::system::find_matching_window(exe_hint.as_deref(), name, self_pid)
                    }) {
                        let _ = glide_core::system::focus_window(existing.hwnd);
                        opened = Some((existing.hwnd, existing.pid));
                        last_target.store(existing.hwnd, Ordering::Relaxed);
                        if existing.monitor_index < mons.len() {
                            active_screen_idx = existing.monitor_index;
                            active_screen_changed = Some(active_screen_idx);
                            mon = mons[active_screen_idx];
                            let _ = ui_tx.send(UiEvent::MonitorsUpdated(mons.clone(), active_screen_idx));
                            (repaint)();
                        }
                        touched_ui = true;
                        done_summaries.push(tf!("Focused {name} (already open)", "Tog fram {name} (redan öppet)"));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };

                if !focused_existing {
                    let pre_hwnds: Vec<u64> = glide_core::system::list_windows(self_pid)
                        .into_iter()
                        .map(|w| w.hwnd)
                        .collect();
                    let launched_hint =
                        glide_core::system::open_known_app_with_options(name, allow_all)?;
                    let wait_hint = launched_hint.or(exe_hint);
                    let wait_name = name.to_string();
                    let cancel_wait = cancel.clone();
                    let found_win = tokio::task::spawn_blocking(move || {
                        glide_core::system::wait_for_app_window(
                            wait_hint.as_deref(),
                            &wait_name,
                            &pre_hwnds,
                            self_pid,
                            4500,
                            &cancel_wait,
                        )
                    })
                    .await
                    .ok()
                    .flatten();

                    waited_for_window = true;
                    if let Some(win) = found_win {
                        let _ = glide_core::system::focus_window(win.hwnd);
                        opened = Some((win.hwnd, win.pid));
                        last_target.store(win.hwnd, Ordering::Relaxed);
                        if win.monitor_index < mons.len() {
                            active_screen_idx = win.monitor_index;
                            active_screen_changed = Some(active_screen_idx);
                            mon = mons[active_screen_idx];
                            let _ = ui_tx.send(UiEvent::MonitorsUpdated(mons.clone(), active_screen_idx));
                            (repaint)();
                        }
                        done_summaries.push(tf!("Opened and focused {name}", "Öppnade {name}"));
                    } else {
                        done_summaries.push(tf!("Opened {name}", "Startade {name}"));
                    }
                    touched_ui = true;
                }

                window = opened.map(|(hwnd, _)| hwnd);
                if i + 1 < count && !allow_all {
                    // The rest is meant for this app, so that is where it may go.
                    let Some((hwnd, pid)) = opened else {
                        left_out += count - i - 1;
                        break;
                    };
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    expected_hwnd = hwnd;
                    just_opened = Some(pid);
                    baseline_focus = uia.lock().await.focus_snapshot(mon).await.ok().flatten();
                }
            }
            "click_control" => {
                let ref_id = s.control_ref.as_deref().unwrap_or("");
                let Some(bound) = bound_refs.iter().find(|b| b.ref_id == ref_id) else {
                    overlay.clear();
                    return Err(t("Paused — that control reference is stale or unknown.", "Pausad. Knappen finns inte längre.").to_string());
                };
                let (px, py) = norm_to_screen_px(mon, bound.item.x, bound.item.y);
                let invoked = uia
                    .lock()
                    .await
                    .invoke_at(&bound.window_id, &bound.control_id, px, py)
                    .await
                    .unwrap_or(false);
                let display = glide_core::approval::visible(&bound.item.name);
                if invoked {
                    touched_ui = true;
                    done_summaries.push(tf!("Activated “{display}” via UIA", "Tryckte på ”{display}”"));
                } else if allow_all {
                    glide_core::system::send_click(px, py, false, 1).map_err(|e| e.to_string())?;
                    touched_ui = true;
                    done_summaries.push(tf!("Clicked “{display}” at ({px},{py})", "Klickade på ”{display}” vid ({px},{py})"));
                } else {
                    overlay.clear();
                    return Err(tf!(
                        "Paused — could not activate control “{display}” directly.", "Pausad. Det gick inte att trycka på ”{display}”."
                    ));
                }
            }
            "click" | "double_click" | "right_click" => {
                let (px, py) = if let (Some(x), Some(y)) = (s.x, s.y) {
                    norm_to_screen_px(mon, x, y)
                } else {
                    glide_core::system::cursor_pixels().map_err(|e| e.to_string())?
                };
                if from_model {
                    animate_ai_cursor(
                        overlay,
                        mon,
                        &visual_annotations,
                        true,
                        px,
                        py,
                        true,
                        cfg.cursor_speed.move_duration_ms(),
                        cancel,
                    )
                    .await;
                }
                let right = s.action == "right_click";
                let count = if s.action == "double_click" { 2 } else { 1 };
                glide_core::system::send_click(px, py, right, count).map_err(|e| e.to_string())?;
                // That was Glide, not the person taking over.
                start_clicks = glide_core::system::clicks_count();
                touched_ui = true;
                done_summaries.push(format!("{} at ({px},{py})", s.action));
            }
            "drag" => {
                let (sx, sy) = norm_to_screen_px(mon, s.x.unwrap_or(500.0), s.y.unwrap_or(500.0));
                let (ex, ey) =
                    norm_to_screen_px(mon, s.to_x.unwrap_or(500.0), s.to_y.unwrap_or(500.0));
                let dur = cfg.cursor_speed.move_duration_ms().max(180);
                let ov_drag = overlay.clone();
                let anns_drag = visual_annotations.clone();
                let cancel_drag = cancel.clone();
                let drag_res = tokio::task::spawn_blocking(move || {
                    glide_core::system::send_drag(sx, sy, ex, ey, dur, &cancel_drag, |cx, cy| {
                        ov_drag.show_with_cursor(
                            mon,
                            Vec::new(),
                            anns_drag.clone(),
                            from_model,
                            Some(crate::overlay::AiCursor {
                                px: cx - mon.x,
                                py: cy - mon.y,
                                clicking: true,
                            }),
                        );
                    })
                })
                .await
                .map_err(|e| e.to_string())?;
                drag_res.map_err(|e| e.to_string())?;
                start_clicks = glide_core::system::clicks_count();
                touched_ui = true;
                done_summaries.push(tf!("Dragged ({sx},{sy}) → ({ex},{ey})", "Drog ({sx},{sy}) → ({ex},{ey})"));
            }
            "move" => {
                let (px, py) = norm_to_screen_px(mon, s.x.unwrap_or(500.0), s.y.unwrap_or(500.0));
                if from_model {
                    animate_ai_cursor(
                        overlay,
                        mon,
                        &visual_annotations,
                        true,
                        px,
                        py,
                        false,
                        cfg.cursor_speed.move_duration_ms(),
                        cancel,
                    )
                    .await;
                }
                glide_core::system::move_cursor(px, py).map_err(|e| e.to_string())?;
                done_summaries.push(tf!("Moved cursor to ({px},{py})", "Flyttade pekaren till ({px},{py})"));
            }
            "scroll" => {
                let dy = s.dy.unwrap_or(0.0).round() as i32;
                let sx = s.x.unwrap_or(500.0);
                let sy = s.y.unwrap_or(500.0);
                let before_scroll = glide_core::system::capture_monitor_jpeg(mon, 65).ok();
                if let (Some(x), Some(y)) = (s.x, s.y) {
                    let (px, py) = norm_to_screen_px(mon, x, y);
                    let _ = glide_core::system::move_cursor(px, py);
                }
                glide_core::system::send_scroll(dy);
                touched_ui = true;
                tokio::time::sleep(std::time::Duration::from_millis(140)).await;
                let moved = before_scroll
                    .and_then(|b| {
                        let a = glide_core::system::capture_monitor_jpeg(mon, 65).ok()?;
                        glide_core::imgcodec::scroll_check_data_url(&b, &a, sx, sy, dy as f64)
                    })
                    .unwrap_or(true);
                if moved {
                    done_summaries.push(tf!("Scrolled {dy}", "Bläddrade {dy}"));
                } else {
                    done_summaries.push(tf!("Scrolled {dy} (page may be at limit)", "Bläddrade {dy} (sidan kan vara slut)"));
                }
            }
            "press" => {
                let chord = s.text.as_deref().unwrap_or("");
                glide_core::system::send_chord(chord).map_err(|e| e.to_string())?;
                touched_ui = true;
                done_summaries.push(tf!("Pressed {}", "Tryckte {}", glide_core::approval::key_names(chord)));
            }
            "type" => {
                let txt = s.text.as_deref().unwrap_or("");
                let mut rest = txt;
                while !rest.is_empty() {
                    if waits {
                        match let_person_finish(person, cancel, say).await {
                            Turned::NewWords => {
                                heard = true;
                                break;
                            }
                            Turned::Back => {
                                (start_clicks, start_strokes) = go_back_to(expected_hwnd).await;
                                say(&progress_text(s, name, i + 1, count));
                            }
                            Turned::No => {}
                        }
                    }
                    if cancel.load(Ordering::SeqCst)
                        || (!allow_all && glide_core::system::is_user_typing())
                    {
                        overlay.clear();
                        return Err(t("Stopped while typing.", "Stoppat medan Glide skrev.").to_string());
                    }
                    let typed = glide_core::system::type_some(rest).map_err(|e| e.to_string())?;
                    rest = &rest[typed..];
                    tokio::time::sleep(std::time::Duration::from_millis(6)).await;
                }
                touched_ui = true;
                done_summaries.push(tf!("Typed {} chars", "Skrev {} tecken", txt.chars().count()));
            }
            "copy_region" => {
                let rx = s.x.unwrap_or(0.0);
                let ry = s.y.unwrap_or(0.0);
                let rw = s.w.unwrap_or(1000.0);
                let rh = s.h.unwrap_or(1000.0);
                glide_core::system::copy_region_to_clipboard(mon, rx, ry, rw, rh)
                    .map_err(|e| e.to_string())?;
                done_summaries.push(t("Copied screen region to clipboard", "Kopierade bilden till urklipp").into());
            }
            action if draws(action) => {
                visual_annotations.extend(annotation(s));
                overlay.show(mon, Vec::new(), visual_annotations.clone(), from_model);
                done_summaries.push(match action {
                    "label" => t("Placed a label", "Satte en etikett"),
                    "arrow" => t("Drew an arrow", "Ritade en pil"),
                    "circle" => t("Drew a circle", "Ritade en ring"),
                    _ => t("Drew a box", "Ritade en ruta"),
                }.into());
            }
            "switch_screen" => {
                let target = if let Some(n) = s.screen {
                    ((n - 1).max(0) as usize).min(mons.len().saturating_sub(1))
                } else {
                    (active_screen_idx + 1) % mons.len().max(1)
                };
                active_screen_idx = target;
                active_screen_changed = Some(target);
                mon = mons[target];
                let _ = ui_tx.send(UiEvent::MonitorsUpdated(mons.clone(), target));
                (repaint)();
                done_summaries.push(tf!("Switched to Screen {}", "Bytte till skärm {}", target + 1));
            }
            "wait" => {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                done_summaries.push(t("Waited 0.5s", "Väntade en halv sekund").into());
            }
            "record" => {
                overlay.clear();
                return Err(no_recording().to_string());
            }
            other => {
                overlay.clear();
                return Err(tf!("Glide can’t do “{}”.", "Glide kan inte göra ”{}”.", glide_core::approval::visible(other)));
            }
        }

        person.acted.store(true, Ordering::SeqCst);
        if heard {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(45)).await;
    }

    if heard {
        done_summaries.push(heard_you().to_string());
    }
    if left_out > 0 {
        done_summaries.push(tf!(
            "Left out the last {left_out} step(s): look at the screen as it is now first", "Hoppade över de sista {left_out} stegen: titta på skärmen som den är nu först"
        ));
    }

    let only_drew = left_out == 0 && !heard && steps.iter().all(|s| draws(&s.action));
    if !visual_annotations.is_empty() {
        let number = overlay.show_drawing(mon, visual_annotations);
        watch_drawing(overlay, number, last_target);
    } else if from_model {
        overlay.clear();
    }

    Ok(BatchOutcome {
        summary: done_summaries.join(" → "),
        active_screen: active_screen_changed,
        waited_for_window,
        window,
        only_drew,
    })
}

fn norm_to_screen_px(mon: MonitorRect, x: f64, y: f64) -> (i32, i32) {
    let px = mon.x + ((mon.width as f64) * x / 1000.0).round() as i32;
    let py = mon.y + ((mon.height as f64) * y / 1000.0).round() as i32;
    (px, py)
}

/// Smoothly glide Glide's dedicated AI pointer overlay to `(target_px, target_py)` using user's `cursor_speed`.
#[allow(clippy::too_many_arguments)]
async fn animate_ai_cursor(
    overlay: &OverlayHandle,
    mon: MonitorRect,
    annotations: &[OverlayAnnotation],
    active_border: bool,
    target_px: i32,
    target_py: i32,
    clicking: bool,
    duration_ms: u64,
    cancel: &Arc<AtomicBool>,
) {
    let (start_px, start_py) = glide_core::system::cursor_pixels().unwrap_or((target_px, target_py));
    if duration_ms == 0 {
        overlay.show_with_cursor(
            mon,
            Vec::new(),
            annotations.to_vec(),
            active_border,
            Some(crate::overlay::AiCursor {
                px: target_px - mon.x,
                py: target_py - mon.y,
                clicking,
            }),
        );
        return;
    }
    // By the clock, since Windows makes each short wait longer than asked for.
    let duration = std::time::Duration::from_millis(duration_ms);
    let began = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let t = (began.elapsed().as_secs_f64() / duration.as_secs_f64()).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        let cx = start_px + ((target_px - start_px) as f64 * eased).round() as i32;
        let cy = start_py + ((target_py - start_py) as f64 * eased).round() as i32;
        overlay.show_with_cursor(
            mon,
            Vec::new(),
            annotations.to_vec(),
            active_border,
            Some(crate::overlay::AiCursor {
                px: cx - mon.x,
                py: cy - mon.y,
                clicking: clicking && t >= 1.0,
            }),
        );
        if t >= 1.0 {
            break;
        }
        let left = duration.saturating_sub(began.elapsed());
        tokio::time::sleep(left.min(std::time::Duration::from_millis(12))).await;
    }
    if clicking {
        tokio::time::sleep(std::time::Duration::from_millis(90)).await;
    }
}

fn heard_you() -> &'static str {
    t(
        "The person said something new, so the remaining steps weren’t done",
        "Personen sa något nytt, så resten av stegen gjordes inte",
    )
}

fn no_recording() -> &'static str {
    t(
        "Glide can’t record the screen yet. The Snipping Tool in Windows can.",
        "Glide kan inte spela in skärmen än. Det kan Skärmklippverktyget i Windows.",
    )
}

/// Sanitize every step description via `glide_core::approval::visible` so hidden BiDi/control chars are exposed.
fn describe_step_sanitized(s: &Step) -> String {
    match s.action.as_str() {
        "open" => tf!(
            "Open app: {}", "Öppna: {}",
            glide_core::approval::visible(s.text.as_deref().unwrap_or(""))
        ),
        "press" => tf!(
            "Press keys: {}", "Tryck: {}",
            glide_core::approval::key_names(s.text.as_deref().unwrap_or(""))
        ),
        "type" => tf!(
            "Type: “{}”", "Skriv: ”{}”",
            glide_core::approval::visible(s.text.as_deref().unwrap_or(""))
        ),
        "click" => tf!(
            "Click at ({:.0}, {:.0})", "Klicka vid ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0)
        ),
        "click_control" => tf!(
            "Click control {}", "Klicka på knappen {}",
            glide_core::approval::visible(s.control_ref.as_deref().unwrap_or(""))
        ),
        "double_click" => tf!(
            "Double-click at ({:.0}, {:.0})", "Dubbelklicka vid ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0)
        ),
        "right_click" => tf!(
            "Right-click at ({:.0}, {:.0})", "Högerklicka vid ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0)
        ),
        "drag" => tf!(
            "Drag from ({:.0}, {:.0}) to ({:.0}, {:.0})", "Dra från ({:.0}, {:.0}) till ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0),
            s.to_x.unwrap_or(0.0),
            s.to_y.unwrap_or(0.0)
        ),
        "scroll" => tf!("Scroll ({:.0})", "Bläddra ({:.0})", s.dy.unwrap_or(0.0)),
        "copy_region" => t("Copy screen region to clipboard", "Kopiera en bild av skärmen till urklipp").to_string(),
        "switch_screen" => tf!("Switch screen ({})", "Byt skärm ({})", s.screen.unwrap_or(1)),
        "circle" => t("Circle something on the screen", "Ringa in något på skärmen").to_string(),
        "arrow" => t("Point with an arrow", "Peka med en pil").to_string(),
        "label" => tf!(
            "Label: {}", "Etikett: {}",
            glide_core::approval::visible(s.text.as_deref().unwrap_or(""))
        ),
        "box" => t("Draw a box on the screen", "Rita en ruta på skärmen").to_string(),
        other => tf!("Action: {}", "Steg: {}", glide_core::approval::visible(other)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_workflow_command(
    prompt: &str,
    store: &Arc<Mutex<WorkflowStore>>,
    cfg: &AppConfig,
    uia: &Arc<Mutex<UiaClient>>,
    overlay: &OverlayHandle,
    last_target: &Arc<AtomicU64>,
    cancel: &Arc<AtomicBool>,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
    person: &Person,
) -> Result<String, String> {
    use glide_core::workflow::{gaps, workflow_command, WorkflowCmd};
    let not_found = |name: &str| tf!("Workflow “{name}” not found. Type `list workflows` to see them.", "Arbetsflödet ”{name}” finns inte. Skriv `list workflows` för att se dem.");
    match workflow_command(prompt) {
        WorkflowCmd::List => {
            let s = store.lock().await;
            if s.items.is_empty() {
                return Ok(t("No saved workflows yet.", "Inga sparade arbetsflöden än.").to_string());
            }
            let names: Vec<&str> = s.items.keys().map(String::as_str).collect();
            Ok(tf!("Saved workflows: {}", "Sparade arbetsflöden: {}", names.join(", ")))
        }
        WorkflowCmd::Save(name, commands) => {
            let steps = workflow_steps(&commands, cfg)?;
            let gap = steps.iter().find_map(|s| gaps(s.text.as_deref()?).pop());
            let mut s = store.lock().await;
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
            let mut s = store.lock().await;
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
            let Some(steps) = store.lock().await.items.get(&name).cloned() else {
                return Err(not_found(&name));
            };
            let steps = fill_workflow(&name, steps, value.as_deref())?;
            execute_validated_batch(
                steps,
                cfg,
                BatchOrigin::Workflow,
                &[],
                uia,
                overlay,
                last_target,
                cancel,
                ui_tx,
                repaint,
                person,
            )
            .await
            .map(|o| o.summary)
        }
        WorkflowCmd::Unclear(why) => Err(why.to_string()),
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
            "record" => return Err(no_recording().to_string()),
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
         • Your AI: {} (key saved: {})",
        "Glide {}\n\
         • Skärmar: {} ({})\n\
         • Bilder av skärmen: {}\n\
         • Kryptering av nycklar (DPAPI): {}\n\
         • Läsa knappar (glide-uia.exe): {}\n\
         • Mikrofoner: {}\n\
         • Lokalt tal (Whisper): {}\n\
         • Din AI: {} (nyckel sparad: {})",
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
        cfg.provider.label(),
        if cfg.has_key_for(cfg.provider) { t("Yes", "Ja") } else { t("No", "Nej") }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn step(action: &str) -> Step {
        Step { action: action.into(), x: Some(1.0), y: Some(1.0), ..Default::default() }
    }

    #[test]
    fn a_click_on_a_screen_the_ai_has_not_seen_waits() {
        let seen = |actions: &[&str]| {
            steps_it_has_seen(&actions.iter().map(|a| step(a)).collect::<Vec<_>>())
        };
        assert_eq!(seen(&["switch_screen", "click"]), 1);
        assert_eq!(seen(&["open", "type", "press", "double_click", "type"]), 3);
        assert_eq!(seen(&["click", "open", "click_control"]), 2);
        assert_eq!(seen(&["switch_screen", "drag"]), 1);
        assert_eq!(seen(&["click", "type", "press"]), 3);
        assert_eq!(seen(&["open", "type"]), 2);
        // A drawing also waits when something may have moved.
        assert_eq!(seen(&["circle", "arrow", "label"]), 3);
        assert_eq!(seen(&["click", "circle"]), 1);
        assert_eq!(seen(&["scroll", "label"]), 1);
        assert_eq!(seen(&["circle", "click"]), 2);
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
    fn the_first_part_starts_before_the_sentence_ends() {
        let early = |words: &str, paused: bool| early_words(words, paused, "sv", false);
        assert_eq!(early("Öppna Chrome och sök", false).as_deref(), Some("Öppna Chrome"));
        // In the middle of a word it could still become something else.
        assert_eq!(early("Öppna Chro", false), None);
        assert_eq!(early("Öppna Chrome.", true).as_deref(), Some("Öppna Chrome."));
        assert_eq!(early("Kopiera", true), None, "this may need a question");
        assert!(can_open("notepad", false));
        assert!(can_open("anteckningar", false) && can_open("Utforskaren", false));
        assert!(!can_open("ett program som inte finns", false));
        assert!(!can_open("notepaf", false), "misheard");
    }

    #[test]
    fn a_live_ai_gets_help_with_opening_only() {
        let app = |words: &str| app_for_live(words, "sv", false);
        assert_eq!(app("Öppna Notepad och skriv").as_deref(), Some("notepad"));
        assert_eq!(app("Öppna Anteknningar och skönt").as_deref(), Some("notepad"));
        for wait in [
            // The live AI does this too, and twice would be wrong.
            "Skrolla ner och klicka",
            "Byt skärm och öppna Notepad",
            "Öppna en ny flik och gå till",
            // Not finished, or not something Glide knows.
            "Öppna Notepad",
            "Öppna dörren och gå ut",
            "Öppna powershell och",
            "Berätta hur man öppnar Notepad och",
        ] {
            assert_eq!(app(wait), None, "{wait}");
        }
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

    #[test]
    fn a_window_opened_early_is_used_once() {
        let person = Person::default();
        person.opened("anteckningar", 7);
        assert_eq!(person.take_opened("chrome"), None);
        assert_eq!(person.take_opened("notepad"), Some(7), "the same app in English");
        assert_eq!(person.take_opened("notepad"), None);
    }

    #[test]
    fn an_early_part_is_told_once() {
        let early = EarlyPart::default();
        early.done("Opened Chrome");
        assert_eq!(early.take(), None, "no sentence is open");
        early.begin();
        early.done("Opened Chrome");
        let done = early.take();
        assert_eq!(done.as_deref(), Some("Opened Chrome"));
        assert_eq!(early.take(), None);
        // The sentence ended with the first part, which finished later.
        early.begin();
        early.take();
        early.done("Opened Chrome");
        assert_eq!(early.take(), None);
        let asked = after_early_part("öppna Chrome och sök efter väder", done.as_deref());
        assert!(asked.starts_with("öppna Chrome och sök") && asked.contains("Opened Chrome"));
        assert_eq!(after_early_part("hej", None), "hej");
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

    #[test]
    fn a_click_is_named_after_the_smallest_control_there() {
        let control = |name: &str, left: f64, w: f64| BoundControlRef {
            ref_id: String::new(),
            window_id: String::new(),
            control_id: String::new(),
            item: UiaControlItem {
                id: String::new(),
                name: name.into(),
                role: "button".into(),
                left,
                top: 0.0,
                w,
                h: 50.0,
                x: 0.0,
                y: 0.0,
            },
        };
        let refs = [control("Toolbar", 0.0, 900.0), control("Save", 100.0, 40.0)];
        assert_eq!(control_at(&refs, 110.0, 10.0), Some("Save"));
        assert_eq!(control_at(&refs, 300.0, 10.0), Some("Toolbar"));
        assert_eq!(control_at(&refs, 950.0, 10.0), None);
    }

    #[tokio::test]
    async fn words_said_to_a_task_are_never_lost() {
        let person = Person::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        assert_eq!(words_on_the_way(&person, &mut rx).await, None);
        tx.send("one".to_string()).unwrap();
        tx.send("two".to_string()).unwrap();
        assert_eq!(words_on_the_way(&person, &mut rx).await.as_deref(), Some("one | two"));
        // The window has told, but the words come a moment later.
        person.new_words.store(true, Ordering::SeqCst);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            tx.send("late".to_string()).unwrap();
            std::future::pending::<()>().await;
        });
        assert_eq!(words_on_the_way(&person, &mut rx).await.as_deref(), Some("late"));
        assert!(!person.new_words.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn glide_waits_while_someone_talks_to_it() {
        let (person, cancel) = (Arc::new(Person::default()), AtomicBool::new(false));
        person.shortcut.store(true, Ordering::SeqCst);
        let other = person.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            other.shortcut.store(false, Ordering::SeqCst);
        });
        let started = std::time::Instant::now();
        assert_eq!(let_person_finish(&person, &cancel, |_| {}).await, Turned::Back);
        assert!(started.elapsed().as_millis() >= 180);
        person.new_words.store(true, Ordering::SeqCst);
        assert_eq!(let_person_finish(&person, &cancel, |_| {}).await, Turned::NewWords);
        // Stop always gets through.
        person.new_words.store(false, Ordering::SeqCst);
        person.writing.store(true, Ordering::SeqCst);
        person.shortcut.store(true, Ordering::SeqCst);
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(let_person_finish(&person, &cancel, |_| {}).await, Turned::Back);
    }

    #[test]
    fn a_follow_up_starts_without_a_picture() {
        assert!(!needs_picture(true, 1));
        assert!(needs_picture(true, 2));
        assert!(needs_picture(false, 1));
    }

    #[test]
    fn numbers_last_20_seconds_in_one_window() {
        let secs = std::time::Duration::from_secs;
        assert!(numbers_hold(secs(19), 5, 5));
        assert!(!numbers_hold(secs(20), 5, 5));
        assert!(!numbers_hold(secs(1), 5, 6));
    }

    #[tokio::test]
    async fn a_stopped_task_ends_before_the_next_one_starts() {
        let working = Arc::new(Working::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let task = |cancel: Arc<AtomicBool>| {
            let running = Arc::new(AtomicBool::new(true));
            working.tasks.fetch_add(1, Ordering::SeqCst);
            let guard = RunningGuard(running.clone(), working.clone());
            ActiveTaskHandle {
                running,
                steer_tx: mpsc::unbounded_channel().0,
                steer_notify: Arc::new(tokio::sync::Notify::new()),
                join: tokio::spawn(async move {
                    let _guard = guard;
                    until_cancelled(&cancel).await;
                }),
            }
        };
        let mut active = Some(task(cancel.clone()));
        end_stopped_task(&mut active, &cancel).await;
        assert!(active.is_some(), "a running task can still be steered");
        assert_eq!(working.tasks.load(Ordering::SeqCst), 1);
        cancel.store(true, Ordering::SeqCst);
        end_stopped_task(&mut active, &cancel).await;
        assert!(active.is_none());
        assert_eq!(working.tasks.load(Ordering::SeqCst), 0);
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
            assert!(!step_needs_approval(BatchOrigin::Model, mode, false, &open_with_run, Some("run")));
            assert!(!step_needs_approval(BatchOrigin::Model, mode, false, &scroll, None));
            assert!(!step_needs_approval(BatchOrigin::Model, mode, false, &press_tab, None));
        }

        // 2. ReviewMode::Never turns off questions for Model actions
        assert!(!step_needs_approval(BatchOrigin::Model, ReviewMode::Never, false, &click_harmless, None));
        assert!(!step_needs_approval(BatchOrigin::Model, ReviewMode::Never, false, &click_pay, Some("pay")));
        assert!(!step_needs_approval(BatchOrigin::Model, ReviewMode::Never, false, &press_enter, Some("send")));

        // 3. ReviewMode::Matters asks ONLY when cost is Some(...) on reviewable steps
        assert!(!step_needs_approval(BatchOrigin::Model, ReviewMode::Matters, false, &click_harmless, None));
        assert!(step_needs_approval(BatchOrigin::Model, ReviewMode::Matters, false, &click_pay, Some("pay")));
        assert!(step_needs_approval(BatchOrigin::Model, ReviewMode::Matters, false, &press_enter, Some("send")));

        // 4. ReviewMode::All asks on every reviewable step
        assert!(step_needs_approval(BatchOrigin::Model, ReviewMode::All, false, &click_harmless, None));
        assert!(step_needs_approval(BatchOrigin::Model, ReviewMode::All, false, &press_enter, None));

        // 5. Local built-in commands run without a question
        for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
            assert!(!step_needs_approval(BatchOrigin::LocalCommand, mode, false, &press_enter, Some("send")));
            assert!(!step_needs_approval(BatchOrigin::LocalCommand, mode, false, &click_harmless, None));
        }

        // 6. Numbered badge clicks ALWAYS ask when allow_all is false, even in Never (ASK-11)
        for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
            assert!(step_needs_approval(BatchOrigin::NumberedClick, mode, false, &click_harmless, None));
        }

        // 7. Sensitive workflow steps ALWAYS ask when allow_all is false, even in Never (ASK-11)
        assert!(step_needs_approval(BatchOrigin::Workflow, ReviewMode::Never, false, &click_pay, Some("pay")));
        assert!(!step_needs_approval(BatchOrigin::Workflow, ReviewMode::Never, false, &click_harmless, None));
        assert!(!step_needs_approval(BatchOrigin::Workflow, ReviewMode::Never, false, &open_with_run, Some("run")));

        // 8. Opt-in `allow_all: true` skips ALL approval prompts across every origin and mode
        for origin in [
            BatchOrigin::LocalCommand,
            BatchOrigin::NumberedClick,
            BatchOrigin::Workflow,
            BatchOrigin::Model,
        ] {
            for mode in [ReviewMode::Never, ReviewMode::Matters, ReviewMode::All] {
                assert!(!step_needs_approval(origin, mode, true, &click_pay, Some("pay")));
                assert!(!step_needs_approval(origin, mode, true, &press_enter, Some("run")));
            }
        }

        // 9. Opt-in `allow_all: true` also permits opening shells on the local fast-path
        assert!(glide_core::commands::parse_local_with_options("öppna powershell", "sv", false).is_none());
        let ps = glide_core::commands::parse_local_with_options("öppna powershell", "sv", true).unwrap();
        let mut ps_steps = vec![step_out_to_step(ps)];
        assert!(glide_core::validate::validate_steps_with_options(&mut ps_steps, false, true).is_ok());

        // 10. Single-use control ref formatting & sanitization
        let prefix = random_ref_prefix();
        assert_eq!(prefix.len(), 13);
        assert!(prefix.starts_with('c'));
        let refs = vec![BoundControlRef {
            ref_id: format!("{prefix}-1"),
            window_id: "win1".into(),
            control_id: "ctrl1".into(),
            item: UiaControlItem {
                id: "ctrl1".into(),
                name: "Save\u{202E}file".into(),
                role: "button".into(),
                left: 100.0,
                top: 100.0,
                w: 80.0,
                h: 30.0,
                x: 140.0,
                y: 115.0,
            },
        }];
        let txt = format_control_refs_for_prompt(&refs, Grid::Thousandths);
        assert!(txt.contains(&format!("{prefix}-1")));
        assert!(txt.contains("[U+202E]"));
        assert!(txt.contains("@(140,115)"));
    }
}
