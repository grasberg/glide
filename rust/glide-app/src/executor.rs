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
use crate::config::{AppConfig, ReviewMode, WorkflowStore};
use crate::overlay::{NumberBadge, OverlayAnnotation, OverlayHandle};
use crate::google::{build_system_prompt, LiveClientInput, LiveServerEvent};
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
    UpdateConfig(AppConfig),
    SelectScreen(usize),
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
    /// The app Glide opened before a live AI asked for it.
    opened_early: std::sync::Mutex<Option<OpenedEarly>>,
}

struct OpenedEarly {
    app: String,
    window: u64,
    at: std::time::Instant,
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

/// What the bar says while Gemini Live hears the person.
fn listening() -> &'static str {
    t("Gemini Live listening…", "Gemini Live lyssnar…")
}

/// A conversation with Gemini Live. It ends when this is dropped.
struct Live {
    tx: mpsc::UnboundedSender<LiveClientInput>,
    /// It began with written words, so the microphone is off, nothing is said
    /// aloud and the screen is only shown when it's needed.
    typed: bool,
    /// What someone wrote, until the AI is done with it.
    request: Option<String>,
    /// How many times the AI has asked for steps since the person said something.
    rounds: usize,
    used: std::time::Instant,
    /// The last picture and when it was sent.
    frame: Option<String>,
    sent: Option<std::time::Instant>,
    text: LiveText,
    last: LastSteps,
}

/// How long a written conversation waits for a follow-up.
const TYPED_REST: std::time::Duration = std::time::Duration::from_secs(60);

impl Live {
    fn begin(cfg: &AppConfig, key: &str, typed: bool) -> (Self, mpsc::UnboundedReceiver<LiveServerEvent>) {
        let mons = glide_core::system::enum_monitors();
        let mon = mons.get(cfg.screen_index).copied().unwrap_or(mons[0]);
        let about = format!("Screen {} ({}×{})", mon.index + 1, mon.width, mon.height);
        let (tx, rx_in) = mpsc::unbounded_channel();
        let (tx_out, events) = mpsc::unbounded_channel();
        crate::google::start(key, cfg.gemini_live_voice.clone(), build_system_prompt(cfg, &about), rx_in, tx_out);
        let live = Self {
            tx,
            typed,
            request: None,
            rounds: 0,
            used: std::time::Instant::now(),
            frame: None,
            sent: None,
            text: LiveText::default(),
            last: LastSteps::default(),
        };
        (live, events)
    }

    fn send(&self, input: LiveClientInput) {
        let _ = self.tx.send(input);
    }

    /// The person said or wrote something new.
    fn person_spoke(&mut self) {
        self.rounds = 0;
        self.last.person_spoke();
        self.used = std::time::Instant::now();
    }

    /// Send a picture of the screen, if there is something new on it.
    fn show_screen(&mut self, screen: usize, even_if_same: bool) {
        let Some(picture) = live_picture(screen) else { return };
        if even_if_same || self.frame.as_ref() != Some(&picture) {
            self.send(LiveClientInput::VideoJpegB64(picture.clone()));
            self.frame = Some(picture);
            self.sent = Some(std::time::Instant::now());
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.send(LiveClientInput::Stop);
    }
}

/// Google takes at most one picture a second from a live conversation.
const LIVE_PICTURE_GAP: std::time::Duration = std::time::Duration::from_millis(1000);
/// How long the screen gets to change after the last step.
const LIVE_SETTLE: std::time::Duration = std::time::Duration::from_millis(320);

fn live_picture(screen: usize) -> Option<String> {
    let mons = glide_core::system::enum_monitors();
    let mon = mons.get(screen).copied().unwrap_or(mons[0]);
    glide_core::system::capture_monitor_jpeg_raw_b64(mon, 60).ok()
}

/// The last steps a live AI got done. Live models often ask for the same ones
/// once more just after hearing that they are done. By then something else may be
/// where they clicked, and the same words would be written twice.
#[derive(Default)]
struct LastSteps(Option<(Vec<Step>, std::time::Instant)>);

impl LastSteps {
    const SOON: std::time::Duration = std::time::Duration::from_secs(4);

    fn done(&mut self, steps: &[Step], now: std::time::Instant) {
        // Going on scrolling or pressing Tab is fine.
        let matters = steps.iter().any(|s| s.action.contains("click") || matches!(s.action.as_str(), "type" | "drag"));
        self.0 = matters.then(|| (steps.to_vec(), now));
    }

    /// The person has said something new, so it may well mean the same thing again.
    fn person_spoke(&mut self) {
        self.0 = None;
    }

    /// What the AI hears instead of getting the same steps again.
    fn refuse(&self, steps: &[Step], now: std::time::Instant) -> Option<&'static str> {
        let (last, at) = self.0.as_ref()?;
        let near = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() <= 20.0,
            // The AI doesn't always say where the thing it names is.
            _ => true,
        };
        let same = |a: &Step, b: &Step| {
            a.action == b.action && a.text == b.text && target_of(a) == target_of(b) && near(a.x, b.x) && near(a.y, b.y)
        };
        (now - *at < Self::SOON && steps.len() == last.len() && steps.iter().zip(last).all(|(a, b)| same(a, b)))
            .then_some("Already done a moment ago, so it was not done again. Look at the newest picture and go on, or say that it is done. To do the same thing several times, send all of it in one call.")
    }
}

/// What a live AI has said, as text. Only the latest answer is shown.
#[derive(Default)]
struct LiveText {
    /// The answer on the screen is finished.
    over: bool,
    last: Option<std::time::Instant>,
}

impl LiveText {
    /// Whether a piece of text belongs to a new answer. Google may send the last
    /// words of one just after saying that it is over.
    fn starts_anew(&mut self, now: std::time::Instant) -> bool {
        let quiet = self.last.replace(now).is_none_or(|at| now - at > std::time::Duration::from_millis(700));
        let anew = self.over && quiet;
        if anew {
            self.over = false;
        }
        anew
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
            vec![step], &c, BatchOrigin::LocalCommand, &uia, &overlay, &last_target,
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
        "click" | "double_click" | "right_click" => match name {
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
    let cmd_bg = cmd_tx.clone();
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
            let workflows = Arc::new(Mutex::new(WorkflowStore::load()));
            let numbers = Arc::new(Mutex::new(NumberOverlayState::default()));

            let mut active_mic: Option<MicCapture> = None;
            let mut active_player: Option<AudioPlayer> = None;
            let (mic_tx, mut mic_rx) = mpsc::unbounded_channel::<MicEvent>();
            let mut live: Option<Live> = None;
            // Each conversation gets its own, so nothing from an old one ends up here.
            let (_, mut live_ev_rx) = mpsc::unbounded_channel::<LiveServerEvent>();

            let emit = |ev: UiEvent| {
                let _ = ui_tx.send(ev);
                (repaint)();
            };
            let ready = || emit(UiEvent::Status { text: t("Ready", "Redo").into(), wave: WaveMode::Idle });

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

            // How often a conversation looks for something new on the screen.
            let mut live_tick = tokio::time::interval(std::time::Duration::from_millis(250));
            live_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            // A built-in command, numbers or a workflow, which need no AI.
            let mut active_task: Option<ActiveTaskHandle> = None;
            // Whisper reads the first words of a sentence beside Gemini Live.
            let mut live_turn = LiveTurn::default();
            let mut live_opening: Option<tokio::task::JoinHandle<()>> = None;
            let live_reading = Arc::new(AtomicBool::new(false));
            let (live_app_tx, mut live_app_rx) = mpsc::unbounded_channel::<(u64, String)>();
            // The microphone is on for a test: what it hears is only shown.
            let mut mic_test = false;

            loop {
                let at_work = live.as_ref().is_some_and(|l| !l.typed || l.request.is_some());
                working.live.store(at_work, Ordering::SeqCst);
                tokio::select! {
                    Some(cmd) = cmd_rx.recv() => {
                        // The words for the AI, and the request they belong to.
                        let mut ask: Option<(String, String)> = None;
                        match cmd {
                            AppCommand::Shutdown => {
                                cancel_bg.store(true, Ordering::SeqCst);
                                overlay.shutdown();
                                if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                drop(live.take());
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
                                live = None;
                                (_, live_ev_rx) = mpsc::unbounded_channel();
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
                                let _ = glide_core::system::set_open_at_login(new_cfg.open_at_login);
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
                            AppCommand::CheckKey(test_cfg) => {
                                let http_c = http.clone();
                                let ui_c = ui_tx.clone();
                                let rp = repaint.clone();
                                tokio::spawn(async move {
                                    let res = crate::google::check_key(&http_c, &test_cfg).await;
                                    let _ = ui_c.send(UiEvent::KeyChecked(res));
                                    (rp)();
                                });
                            }
                            AppCommand::RunSelfCheck => {
                                let report = run_diagnostics(&cfg, &uia).await;
                                emit(UiEvent::DiagnosticReport(report));
                            }
                            cmd @ (AppCommand::ToggleMic | AppCommand::Talk(_) | AppCommand::TestMic(_)) => {
                                let on = active_mic.is_some();
                                let (want, test) = match cmd {
                                    AppCommand::Talk(want) => (want, false),
                                    AppCommand::TestMic(want) => (want, true),
                                    _ => (!on, false),
                                };
                                // Letting go of the shortcut ends a sentence, not the conversation.
                                let goes_on = matches!(cmd, AppCommand::Talk(false)) && live.is_some();
                                if want == on || goes_on {
                                    continue;
                                }
                                if on {
                                    if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                    mic_test = false;
                                    live = None;
                                    if let Some(ref p) = active_player {
                                        p.interrupt();
                                    }
                                    active_player = None;
                                    level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                    emit(UiEvent::MicState(false));
                                    ready();
                                } else {
                                    // A Stop from before this belongs to the past.
                                    end_stopped_task(&mut active_task, &cancel_bg).await;
                                    cancel_bg.store(false, Ordering::SeqCst);
                                    let c = cfg.lock().await.clone();
                                    if test {
                                        // A test never leaves the PC.
                                        live = None;
                                    } else {
                                        let key = match c.ready_key() {
                                            Ok(key) => key,
                                            Err(why) => {
                                                emit(UiEvent::Error(why));
                                                continue;
                                            }
                                        };
                                        if live.is_none() {
                                            let (new, events) = Live::begin(&c, &key, false);
                                            (live, live_ev_rx) = (Some(new), events);
                                        }
                                        if let Some(l) = live.as_mut() {
                                            // Someone who wrote first can go on by talking.
                                            l.typed = false;
                                            l.person_spoke();
                                            l.text.over = true;
                                            l.frame = None;
                                        }
                                        // Only start speaker output when user wants voice replies (`Text only` stays silent!)
                                        active_player = c
                                            .gemini_live_reply_audio
                                            .then(|| AudioPlayer::start(level_bg.clone()).ok())
                                            .flatten();
                                    }
                                    let pref = Some(c.mic_device.trim()).filter(|name| !name.is_empty());
                                    let emit_early = !test && c.act_while_speaking;
                                    if test || emit_early {
                                        // Load it now, or the first sentence is over before it's ready.
                                        let whisper = whisper.clone();
                                        tokio::spawn(async move {
                                            let _ = whisper.lock().await.ensure_started().await;
                                        });
                                    }
                                    live_turn.person_begins();
                                    live_turn.next_sentence();
                                    match MicCapture::start(
                                        16_000,
                                        !test,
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
                                            let label = if test { t("Listening…", "Lyssnar…") } else { listening() };
                                            emit(UiEvent::Status { text: label.into(), wave: WaveMode::Listening });
                                        }
                                        Err(e) => {
                                            live = None;
                                            active_player = None;
                                            emit(if test { UiEvent::Heard(Err(e)) } else { UiEvent::Error(e) });
                                            emit(UiEvent::MicState(false));
                                        }
                                    }
                                }
                            }
                            AppCommand::Continue(request) => ask = Some((continue_text(&request), request)),
                            AppCommand::SendPrompt(prompt) => {
                                let trimmed = prompt.trim().to_string();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if glide_core::commands::spoken_stop(&trimmed) {
                                    let _ = cmd_bg.send(AppCommand::StopAll);
                                    continue;
                                }
                                end_stopped_task(&mut active_task, &cancel_bg).await;
                                // One at a time (RUN-3). The task notices the new words and ends.
                                if let Some(running) = active_task.as_ref().map(|task| task.running.clone()) {
                                    if running.load(Ordering::SeqCst) {
                                        let (cmd_bg, cancel) = (cmd_bg.clone(), cancel_bg.clone());
                                        person_bg.new_words.store(true, Ordering::SeqCst);
                                        tokio::spawn(async move {
                                            while running.load(Ordering::SeqCst) {
                                                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                                            }
                                            // Stop throws away what was waiting, too.
                                            if !cancel.load(Ordering::SeqCst) {
                                                let _ = cmd_bg.send(AppCommand::SendPrompt(trimmed));
                                            }
                                        });
                                        continue;
                                    }
                                }
                                let c = cfg.lock().await.clone();
                                let numbers_on = numbers.lock().await.active;
                                if needs_no_ai(&trimmed, numbers_on, &c) {
                                    cancel_bg.store(false, Ordering::SeqCst);
                                    active_task = Some(spawn_local_task(
                                        trimmed, &cfg, &uia, &workflows, &numbers, &overlay, &target_bg,
                                        &cancel_bg, &ui_tx, &repaint, &working, &person_bg,
                                    ));
                                } else {
                                    ask = Some((trimmed.clone(), trimmed));
                                }
                            }
                        }

                        let Some((words, request)) = ask else { continue };
                        end_stopped_task(&mut active_task, &cancel_bg).await;
                        let c = cfg.lock().await.clone();
                        emit(UiEvent::ReplyReset);
                        overlay.clear_drawing(None);
                        let key = match c.ready_key() {
                            Ok(key) => key,
                            Err(why) => {
                                emit(UiEvent::Error(why));
                                ready();
                                continue;
                            }
                        };
                        cancel_bg.store(false, Ordering::SeqCst);
                        person_bg.new_words.store(false, Ordering::SeqCst);
                        person_bg.acted.store(words != request, Ordering::SeqCst);
                        if live.is_none() {
                            let (new, events) = Live::begin(&c, &key, true);
                            (live, live_ev_rx) = (Some(new), events);
                            live_turn.person_begins();
                        }
                        if let Some(l) = live.as_mut() {
                            l.person_spoke();
                            l.request = Some(request);
                            l.text.over = true;
                            // A question about the conversation itself needs no picture.
                            if !glide_core::conversation::is_conversation_followup(&words) {
                                l.show_screen(c.screen_index, true);
                            }
                            l.send(LiveClientInput::Text(words));
                        }
                        emit(UiEvent::Status { text: t("Thinking…", "Tänker…").into(), wave: WaveMode::Thinking });
                    }

                    Some(mic_ev) = mic_rx.recv() => {
                        match mic_ev {
                            MicEvent::LivePcm16(pcm) => {
                                if let Some(ref l) = live {
                                    l.send(LiveClientInput::AudioPcm16k(pcm));
                                }
                            }
                            MicEvent::LiveSentenceEnd => live_turn.next_sentence(),
                            MicEvent::PartialWav(wav) => {
                                if live.is_none()
                                    || !live_turn.may_listen()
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
                                    let heard = whisper.lock().await.transcribe(wav, lang, early_hint(lang)).await;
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
                            MicEvent::UtteranceWav(wav) if mic_test => {
                                if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                while mic_rx.try_recv().is_ok() {}
                                mic_test = false;
                                level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                emit(UiEvent::MicState(false));
                                emit(UiEvent::Status { text: t("Transcribing locally…", "Gör tal till text…").into(), wave: WaveMode::Thinking });
                                let lang = cfg.lock().await.language.code();
                                let heard = whisper.lock().await.transcribe(wav, lang, "").await;
                                emit(UiEvent::Heard(heard));
                                ready();
                            }
                            MicEvent::UtteranceWav(_) => {}
                        }
                    }

                    Some((sentence, app)) = live_app_rx.recv() => {
                        // One at a time (RUN-3), and never after Stop.
                        let busy = active_task.as_ref().is_some_and(|t| t.running.load(Ordering::SeqCst))
                            || live_opening.as_ref().is_some_and(|t| !t.is_finished());
                        if live.is_some()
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
                        let Some(l) = live.as_mut() else { continue };
                        match live_ev {
                            LiveServerEvent::Ready if l.typed => {}
                            LiveServerEvent::Ready => {
                                emit(UiEvent::Status { text: t("Gemini Live connected", "Gemini Live är ansluten").into(), wave: WaveMode::Listening });
                            }
                            LiveServerEvent::TurnOver => {
                                live_turn.ai_pauses();
                                l.text.over = true;
                                if !live_turn.ai {
                                    l.request = None;
                                    l.used = std::time::Instant::now();
                                    if l.typed {
                                        if !overlay.drawing_is_up(None) {
                                            overlay.clear();
                                        }
                                        ready();
                                    }
                                }
                            }
                            LiveServerEvent::AudioPcm24k(pcm) => {
                                live_turn.ai_talks();
                                if let Some(ref p) = active_player {
                                    p.push_pcm16(&pcm, 24_000);
                                }
                                if !l.typed && glide_core::audio::is_loud(&pcm) {
                                    emit(UiEvent::Status { text: t("Speaking…", "Pratar…").into(), wave: WaveMode::Speaking });
                                }
                            }
                            LiveServerEvent::InputTranscript(heard) => {
                                // Google sends this when the sentence is over.
                                live_turn.next_sentence();
                                l.person_spoke();
                                let heard = heard.trim().to_string();
                                if heard.is_empty() {
                                    continue;
                                }
                                if glide_core::commands::spoken_stop(&heard) {
                                    let _ = cmd_bg.send(AppCommand::StopAll);
                                    continue;
                                }
                                let short = glide_core::approval::visible(&heard);
                                emit(UiEvent::Status {
                                    text: tf!("Heard: {short}", "Hörde: {short}"),
                                    wave: WaveMode::Listening,
                                });
                                // The AI hears these too, and knows that they aren't for it.
                                let c = cfg.lock().await.clone();
                                let numbers_on = numbers.lock().await.active;
                                let busy = active_task.as_ref().is_some_and(|t| t.running.load(Ordering::SeqCst));
                                if glide_core::workflow::only_by_typing(&heard) {
                                    emit(UiEvent::Error(t("Type that in the bar. Workflows are only saved and deleted by typing.", "Skriv det i rutan. Arbetsflöden sparas och tas bara bort genom att skriva.").into()));
                                } else if !busy && for_glide_itself(&heard, numbers_on, &c) {
                                    active_task = Some(spawn_local_task(
                                        heard, &cfg, &uia, &workflows, &numbers, &overlay, &target_bg,
                                        &cancel_bg, &ui_tx, &repaint, &working, &person_bg,
                                    ));
                                }
                            }
                            LiveServerEvent::TextDelta(t) => {
                                if l.text.starts_anew(std::time::Instant::now()) {
                                    emit(UiEvent::ReplyReset);
                                }
                                emit(UiEvent::ReplyDelta(t));
                            }
                            LiveServerEvent::Interrupted => {
                                live_turn.person_begins();
                                l.text.over = true;
                                if let Some(ref p) = active_player {
                                    p.interrupt();
                                }
                                if !l.typed {
                                    emit(UiEvent::Status { text: t("Listening…", "Lyssnar…").into(), wave: WaveMode::Listening });
                                }
                            }
                            LiveServerEvent::ToolCall { id, steps } => {
                                live_turn.ai_asks_for_steps();
                                l.text.over = true;
                                l.rounds += 1;
                                if l.rounds > MAX_ROUNDS && !l.typed {
                                    l.send(LiveClientInput::ToolResponse { id, result: format!(
                                        "Not done. Glide pauses after {MAX_ROUNDS} rounds. Tell the person how far you got and ask if you should go on."
                                    ) });
                                    continue;
                                }
                                if let Some(why) = steps.as_ref().ok().and_then(|s| l.last.refuse(s, std::time::Instant::now())) {
                                    l.send(LiveClientInput::ToolResponse { id, result: why.into() });
                                    continue;
                                }
                                // What was opened early or asked for here has to be done first (RUN-3).
                                if let Some(opening) = live_opening.take() { let _ = opening.await; }
                                while active_task.as_ref().is_some_and(|t| t.running.load(Ordering::SeqCst))
                                    && !cancel_bg.load(Ordering::SeqCst)
                                {
                                    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                                }
                                let c = cfg.lock().await.clone();
                                let asked = steps.clone().unwrap_or_default();
                                let result = match steps {
                                    _ if l.rounds > MAX_ROUNDS => Err(tf!(
                                        "Paused after {MAX_ROUNDS} rounds, before the AI said it was finished. Check how far it got, then press Continue.", "Pausad efter {MAX_ROUNDS} rundor, innan AI:n sa att den var klar. Se hur långt den kom och välj sedan Fortsätt."
                                    )),
                                    Ok(steps) => execute_validated_batch(
                                        steps,
                                        &c,
                                        BatchOrigin::Model,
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
                                // Nothing leaves the PC after Stop, which is on its way here.
                                if cancel_bg.load(Ordering::SeqCst) {
                                    continue;
                                }
                                let result = match result {
                                    Ok(outcome) => {
                                        if let Some(scr) = outcome.active_screen {
                                            cfg.lock().await.screen_index = scr;
                                        }
                                        l.last.done(&asked, std::time::Instant::now());
                                        outcome.summary
                                    }
                                    // What someone wrote waits for them when it can't go on.
                                    Err(e) if l.typed => {
                                        let request = l.request.take();
                                        live = None;
                                        overlay.clear();
                                        emit(UiEvent::Error(e));
                                        if let Some(request) = request {
                                            emit(UiEvent::Unfinished { request, begun: person_bg.acted.load(Ordering::SeqCst) });
                                        }
                                        ready();
                                        continue;
                                    }
                                    Err(e) => format!("Blocked: {e}"),
                                };
                                // The AI goes on as soon as it hears this, so it needs the screen as it is now.
                                let settled = l.sent
                                    .map_or(LIVE_SETTLE, |at| LIVE_SETTLE.max(LIVE_PICTURE_GAP.saturating_sub(at.elapsed())));
                                tokio::select! {
                                    _ = tokio::time::sleep(settled) => {}
                                    _ = until_cancelled(&cancel_bg) => continue,
                                }
                                let screen = cfg.lock().await.screen_index;
                                l.show_screen(screen, true);
                                l.send(LiveClientInput::ToolResponse { id, result });
                                l.used = std::time::Instant::now();
                                if l.typed {
                                    emit(UiEvent::Status { text: t("Thinking…", "Tänker…").into(), wave: WaveMode::Thinking });
                                }
                            }
                            LiveServerEvent::Closed(msg) => {
                                let (typed, request) = (l.typed, l.request.take());
                                live = None;
                                // Nobody is waiting for a conversation that rests.
                                if typed && request.is_none() {
                                    continue;
                                }
                                if let Some(m) = active_mic.take() { m.stop_and_discard(); }
                                active_player = None;
                                level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                emit(UiEvent::MicState(false));
                                // The session ended without the person asking, so say why.
                                emit(UiEvent::Error(msg));
                                if let Some(request) = request {
                                    emit(UiEvent::Unfinished { request, begun: person_bg.acted.load(Ordering::SeqCst) });
                                }
                                ready();
                            }
                        }
                    }

                    _ = live_tick.tick(), if live.is_some() => {
                        let screen = cfg.lock().await.screen_index;
                        let Some(l) = live.as_mut() else { continue };
                        if l.typed {
                            // The screen is only shown when someone asks for something.
                            if l.request.is_none() && l.used.elapsed() > TYPED_REST {
                                live = None;
                            }
                        } else if l.sent.is_none_or(|at| at.elapsed() >= LIVE_PICTURE_GAP) {
                            l.show_screen(screen, false);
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
fn spawn_local_task(
    prompt: String,
    cfg: &Arc<Mutex<AppConfig>>,
    uia: &Arc<Mutex<UiaClient>>,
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
    person.acted.store(false, Ordering::SeqCst);
    let running = Arc::new(AtomicBool::new(true));
    working.tasks.fetch_add(1, Ordering::SeqCst);
    let guard = RunningGuard(running.clone(), working.clone());
    let (cfg, uia, workflows, numbers) = (cfg.clone(), uia.clone(), workflows.clone(), numbers.clone());
    let (overlay, last_target, cancel) = (overlay.clone(), last_target.clone(), cancel.clone());
    let (ui_tx, repaint, person) = (ui_tx.clone(), repaint.clone(), person.clone());
    let join = tokio::spawn(async move {
        let _guard = guard;
        do_without_ai(
            prompt, cfg, uia, workflows, numbers, overlay, last_target, cancel, ui_tx, repaint, person,
        )
        .await;
    });
    ActiveTaskHandle { running, join }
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

/// Words that Glide acts on itself even when someone says them to the AI.
fn for_glide_itself(words: &str, numbers_on: bool, cfg: &AppConfig) -> bool {
    glide_core::numbers_cmd::number_command(words, numbers_on, cfg.language.code()).is_some()
        || glide_core::workflow::is_workflow(words)
}

fn is_self_check(words: &str) -> bool {
    matches!(
        words.trim().to_lowercase().as_str(),
        "check my computer" | "kolla min dator" | "diagnostics" | "status"
    )
}

/// The self-check, numbers, workflows and built-in commands. Everything else is for the AI.
fn needs_no_ai(words: &str, numbers_on: bool, cfg: &AppConfig) -> bool {
    is_self_check(words)
        || for_glide_itself(words, numbers_on, cfg)
        || glide_core::commands::parse_local_with_options(words, cfg.language.code(), cfg.allow_all).is_some()
}

/// Do what `needs_no_ai` found.
#[allow(clippy::too_many_arguments)]
async fn do_without_ai(
    prompt: String,
    cfg_arc: Arc<Mutex<AppConfig>>,
    uia: Arc<Mutex<UiaClient>>,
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
    let cfg = cfg_arc.lock().await.clone();
    emit(UiEvent::ReplyReset);
    overlay.clear_drawing(None);

    // 1. Built-in self-check command (local)
    if is_self_check(&prompt) {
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
                emit(UiEvent::ReplyComplete(outcome.summary));
            }
            Err(e) => {
                emit(UiEvent::Error(e));
                if !cancel.load(Ordering::SeqCst) {
                    emit(UiEvent::Unfinished { request: prompt.clone(), begun: false });
                }
            }
        }
        emit(UiEvent::Status {
            text: t("Ready", "Redo").into(),
            wave: WaveMode::Idle,
        });
    }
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
            "click" | "double_click" | "right_click" | "drag" if moved_on => {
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

#[derive(Debug, Clone)]
struct BatchOutcome {
    summary: String,
    active_screen: Option<usize>,
    /// The window of the app it opened last.
    window: Option<u64>,
}

/// Core safety gate + UIA probe + pixel guard + Win32 executor for any batch of 1..=8 steps.
#[allow(clippy::too_many_arguments)]
async fn execute_validated_batch(
    mut steps: Vec<Step>,
    cfg: &AppConfig,
    origin: BatchOrigin,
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
    glide_core::validate::validate_steps_with_options(&mut steps, from_model, allow_all)
        .map_err(|e| tf!("Blocked invalid action batch: {e}", "Stoppade felaktiga steg: {e}"))?;
    let mut left_out = 0;
    if from_model {
        let seen = steps_it_has_seen(&steps);
        left_out = steps.len() - seen;
        steps.truncate(seen);
    }

    if waits && let_person_finish(person, cancel, say).await == Turned::NewWords {
        return Ok(BatchOutcome {
            summary: heard_you().to_string(),
            active_screen: None,
            window: None,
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
    let mut window = None;
    let mut mon = mons[active_screen_idx];

    // When opt-in `allow_all` is enabled, skip UIA probing, baseline capture, and approval prompts completely.
    let mut names: Vec<Option<String>> = Vec::new();
    // The things that were found by name.
    let mut found: Vec<Option<String>> = Vec::new();
    // A click that has nowhere to go. It ends the group.
    let mut lost: Option<String> = None;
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

        // Before anything is asked, so the question is about the place that will be clicked.
        if from_model {
            for s in steps.iter_mut() {
                found.push(aim(uia, mon, s).await);
            }
            if let Some(i) = steps.iter().position(|s| nowhere(s).is_some()) {
                lost = nowhere(&steps[i]);
                left_out += steps.len() - i - 1;
                steps.truncate(i);
            }
        }

        // After an app is opened, nobody knows yet where the keys will go.
        let mut app_opened = false;
        for s in &steps {
            app_opened |= s.action == "open";
            let app_id = app_id.filter(|_| !app_opened);
            let reviewable = glide_core::controls::needs_review(&s.action, s.text.as_deref());
            let probed_item: Option<UiaControlItem> = if matches!(s.action.as_str(), "click" | "double_click" | "right_click") {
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

            let cost = if reviewable {
                glide_core::controls::classify_cost(
                    &s.action,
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
    for (i, step) in steps.iter().enumerate() {
        let mut step = step.clone();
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
        if from_model && allow_all {
            found.push(aim(uia, mon, &mut step).await);
            lost = nowhere(&step);
            if lost.is_some() {
                left_out += count - i - 1;
                break;
            }
        }
        let s = &step;
        let by_name = found.get(i).and_then(Option::as_deref);
        let name = names.get(i).and_then(Option::as_deref).or(by_name);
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

        // Glide's bar may be in the way of what the AI points at.
        let _through = match (s.action.as_str(), s.x, s.y) {
            ("click" | "double_click" | "right_click" | "drag" | "scroll", Some(x), Some(y)) if from_model => {
                let mut places = vec![norm_to_screen_px(mon, x, y)];
                if let (Some(x), Some(y)) = (s.to_x, s.to_y) {
                    places.push(norm_to_screen_px(mon, x, y));
                }
                Some(glide_core::system::let_through(&places))
            }
            _ => None,
        };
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
                if cancel.load(Ordering::SeqCst) {
                    overlay.clear();
                    return Err(t("Stopped by user.", "Stoppat.").to_string());
                }
                let right = s.action == "right_click";
                let count = if s.action == "double_click" { 2 } else { 1 };
                glide_core::system::send_click(px, py, right, count).map_err(|e| e.to_string())?;
                // That was Glide, not the person taking over.
                start_clicks = glide_core::system::clicks_count();
                touched_ui = true;
                done_summaries.push(clicked(s, by_name.is_some()));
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
                done_summaries.push(tf!(
                    "Dragged ({:.0}, {:.0}) → ({:.0}, {:.0})", "Drog ({:.0}, {:.0}) → ({:.0}, {:.0})",
                    s.x.unwrap_or(500.0), s.y.unwrap_or(500.0), s.to_x.unwrap_or(500.0), s.to_y.unwrap_or(500.0)
                ));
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
                done_summaries.push(tf!(
                    "Moved cursor to ({:.0}, {:.0})", "Flyttade pekaren till ({:.0}, {:.0})",
                    s.x.unwrap_or(500.0), s.y.unwrap_or(500.0)
                ));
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
    done_summaries.extend(lost);
    if left_out > 0 {
        done_summaries.push(tf!(
            "Left out the last {left_out} step(s): look at the screen as it is now first", "Hoppade över de sista {left_out} stegen: titta på skärmen som den är nu först"
        ));
    }

    if !visual_annotations.is_empty() {
        let number = overlay.show_drawing(mon, visual_annotations);
        watch_drawing(overlay, number, last_target);
    } else if from_model {
        overlay.clear();
    }

    Ok(BatchOutcome {
        summary: done_summaries.join(" → "),
        active_screen: active_screen_changed,
        window,
    })
}

fn clicks(action: &str) -> bool {
    matches!(action, "click" | "double_click" | "right_click")
}

/// The words on what the AI wants to click or show, if it gave any.
fn target_of(s: &Step) -> Option<&str> {
    let words = s.target.as_deref()?.trim();
    ((clicks(&s.action) || matches!(s.action.as_str(), "circle" | "box" | "arrow"))
        && !words.is_empty()
        && words.chars().count() <= 120)
        .then_some(words)
}

/// Move a click or a drawing to the thing with the words the AI gave, when it is
/// close to where the AI points. An AI reads a button better than it measures
/// where it is. Returns the thing's own name.
async fn aim(uia: &Arc<Mutex<UiaClient>>, mon: MonitorRect, s: &mut Step) -> Option<String> {
    let words = target_of(s)?.to_string();
    let at = match s.action.as_str() {
        "arrow" => (s.to_x, s.to_y),
        "circle" | "box" => (
            s.x.map(|x| x + s.w.unwrap_or(0.0) / 2.0),
            s.y.map(|y| y + s.h.unwrap_or(0.0) / 2.0),
        ),
        _ => (s.x, s.y),
    };
    let at = match at {
        (Some(x), Some(y)) => Some(norm_to_screen_px(mon, x, y)),
        _ => None,
    };
    let reach = mon.width as f64 * 0.15;
    let thing = uia.lock().await.find_named(&words, at, reach).await?;
    put_on(s, &thing, mon)?;
    Some(glide_core::controls::clean_name(&thing.name))
}

/// Put a step on the thing it's meant for.
fn put_on(s: &mut Step, thing: &crate::servers::FoundControl, mon: MonitorRect) -> Option<()> {
    let place = screen_px_to_norm(mon, thing.x, thing.y)?;
    match s.action.as_str() {
        "arrow" => (s.to_x, s.to_y) = place,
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
        _ => (s.x, s.y) = place,
    }
    Some(())
}

/// Why a click can't be done: nobody knows where. It must never land wherever
/// the pointer happens to be.
fn nowhere(s: &Step) -> Option<String> {
    if !clicks(&s.action) || (s.x.is_some() && s.y.is_some()) {
        return None;
    }
    Some(match target_of(s).map(glide_core::approval::visible) {
        Some(words) => tf!(
            "Didn’t click “{words}”: there is none by that name, or more than one. Give x and y too",
            "Klickade inte på ”{words}”: det finns ingen med det namnet, eller flera. Ange x och y också"
        ),
        None => t("Didn’t click: x and y are missing", "Klickade inte: x och y saknas").to_string(),
    })
}

/// The place on Glide's grid that becomes this pixel again, if it's on this screen.
fn screen_px_to_norm(mon: MonitorRect, px: i32, py: i32) -> Option<(Option<f64>, Option<f64>)> {
    let (x, y) = (px - mon.x, py - mon.y);
    ((0..mon.width).contains(&x) && (0..mon.height).contains(&y)).then(|| {
        (Some(x as f64 * 1000.0 / mon.width as f64), Some(y as f64 * 1000.0 / mon.height as f64))
    })
}

/// What the AI is told about a click. Places are in thousandths, as it counts them.
fn clicked(s: &Step, by_name: bool) -> String {
    let (x, y) = (s.x.unwrap_or(0.0), s.y.unwrap_or(0.0));
    let how = match s.action.as_str() {
        "double_click" => t("Double-clicked", "Dubbelklickade"),
        "right_click" => t("Right-clicked", "Högerklickade"),
        _ => t("Clicked", "Klickade"),
    };
    let words = target_of(s).map(glide_core::approval::visible);
    match words {
        Some(words) if by_name => tf!("{how} “{words}”", "{how} på ”{words}”"),
        Some(words) => tf!(
            "{how} at ({x:.0}, {y:.0}), but found nothing named “{words}” there. Check the new picture",
            "{how} vid ({x:.0}, {y:.0}), men hittade inget med namnet ”{words}” där. Titta på den nya bilden"
        ),
        None => tf!("{how} at ({x:.0}, {y:.0})", "{how} vid ({x:.0}, {y:.0})"),
    }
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
        assert_eq!(seen(&["click", "open", "right_click"]), 2);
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
    fn a_place_found_by_name_becomes_the_same_pixel() {
        let mon = MonitorRect {
            index: 1, primary: false, x: 2560, y: 95, width: 1920, height: 1080,
            work_x: 2560, work_y: 95, work_width: 1920, work_height: 1040,
        };
        for (px, py) in [(2560, 95), (2561, 96), (3333, 777), (4479, 1174)] {
            let (x, y) = screen_px_to_norm(mon, px, py).unwrap();
            assert_eq!(norm_to_screen_px(mon, x.unwrap(), y.unwrap()), (px, py));
        }
        assert!(screen_px_to_norm(mon, 2559, 95).is_none());
        assert!(screen_px_to_norm(mon, 2560, 1175).is_none());
    }

    #[test]
    fn the_ai_hears_what_was_clicked_the_way_it_counts() {
        let mut click = Step { x: Some(250.4), y: Some(500.0), ..step("click") };
        assert_eq!(clicked(&click, false), "Clicked at (250, 500)");
        click.target = Some(" Send\u{202E} ".into());
        assert_eq!(clicked(&click, true), "Clicked “Send[U+202E]”");
        assert!(clicked(&click, false).contains("found nothing named “Send"));
        click.target = Some("x".repeat(121));
        assert_eq!(clicked(&click, false), "Clicked at (250, 500)");
        // Only clicks go to a thing by its name.
        assert!(target_of(&Step { target: Some("Send".into()), ..step("drag") }).is_none());
    }

    #[test]
    fn a_click_without_a_place_never_goes_to_the_pointer() {
        let mut click = Step { action: "click".into(), target: Some("Skicka".into()), ..Default::default() };
        assert!(nowhere(&click).is_some_and(|why| why.contains("“Skicka”")));
        click.target = None;
        assert!(nowhere(&click).is_some());
        assert!(nowhere(&step("click")).is_none());
        assert!(nowhere(&Step { action: "scroll".into(), ..Default::default() }).is_none());
    }

    #[test]
    fn a_drawing_goes_around_the_thing_it_shows() {
        let mon = MonitorRect {
            index: 0, primary: true, x: 0, y: 0, width: 2000, height: 1000,
            work_x: 0, work_y: 0, work_width: 2000, work_height: 1000,
        };
        let thing = crate::servers::FoundControl { name: "Spara".into(), x: 150, y: 20, left: 100, top: 4, width: 100, height: 32 };
        let mut circle = Step { w: Some(400.0), h: Some(400.0), ..step("circle") };
        put_on(&mut circle, &thing, mon).unwrap();
        assert_eq!((circle.x, circle.w), (Some(46.0), Some(58.0)));
        assert_eq!((circle.y, circle.h), (Some(0.0), Some(44.0)), "it stops at the edge of the screen");
        let mut arrow = step("arrow");
        put_on(&mut arrow, &thing, mon).unwrap();
        assert_eq!((arrow.x, arrow.to_x, arrow.to_y), (Some(1.0), Some(75.0), Some(20.0)));
        let mut click = step("click");
        put_on(&mut click, &thing, mon).unwrap();
        assert_eq!((click.x, click.y), (Some(75.0), Some(20.0)));
    }

    #[test]
    fn a_live_ai_gets_the_same_steps_only_once() {
        let start = std::time::Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let click = |target: &str, y: f64| Step {
            target: Some(target.into()), x: Some(300.0), y: Some(y), ..step("click")
        };
        let mut last = LastSteps::default();
        assert!(last.refuse(&[click("Nästa", 100.0)], at(0)).is_none());
        last.done(&[click("Nästa", 100.0)], at(0));
        assert!(last.refuse(&[Step { x: None, y: None, ..click("Nästa", 0.0) }], at(900)).is_some());
        assert!(last.refuse(&[click("Nästa", 104.0)], at(900)).is_some());
        assert!(last.refuse(&[click("Nästa", 104.0)], at(4100)).is_none(), "long enough ago");
        assert!(last.refuse(&[click("Spara", 100.0)], at(900)).is_none());
        // The same words in another row.
        assert!(last.refuse(&[click("Nästa", 160.0)], at(900)).is_none());
        // Several at once are meant.
        assert!(last.refuse(&[click("Nästa", 100.0), click("Nästa", 100.0)], at(900)).is_none());
        last.person_spoke();
        assert!(last.refuse(&[click("Nästa", 100.0)], at(900)).is_none());
        let write = |text: &str| Step { text: Some(text.into()), ..step("type") };
        last.done(&[click("Nästa", 100.0), write("hej")], at(1000));
        assert!(last.refuse(&[click("Nästa", 100.0)], at(1100)).is_none(), "something came after it");
        assert!(last.refuse(&[click("Nästa", 100.0), write("hej")], at(1100)).is_some());
        assert!(last.refuse(&[click("Nästa", 100.0), write("då")], at(1100)).is_none());
        last.done(&[step("scroll")], at(2000));
        assert!(last.refuse(&[step("scroll")], at(2100)).is_none(), "going on scrolling is fine");
    }

    #[test]
    fn only_the_latest_live_answer_is_shown() {
        let start = std::time::Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let mut text = LiveText { over: true, last: None };
        assert!(text.starts_anew(at(0)), "a new conversation");
        assert!(!text.starts_anew(at(100)));
        assert!(!text.starts_anew(at(3000)), "a pause in the middle of an answer");
        text.over = true;
        assert!(!text.starts_anew(at(3200)), "the last words come late");
        assert!(text.starts_anew(at(5000)));
        assert!(!text.starts_anew(at(5050)));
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
    fn only_what_needs_no_ai_stays_on_the_pc() {
        let cfg = AppConfig { language: crate::config::Language::Sv, ..Default::default() };
        for words in ["öppna anteckningar", "visa nummer", "status", "run workflow find-text with x", "Skrolla ner"] {
            assert!(needs_no_ai(words, false, &cfg), "{words}");
        }
        for words in ["klicka på Skicka", "vad är klockan i Tokyo?", "öppna Chrome och sök efter väder"] {
            assert!(!needs_no_ai(words, false, &cfg), "{words}");
        }
        // A number means something only while numbers are shown.
        assert!(needs_no_ai("klicka 7", true, &cfg));
        // Said aloud, the AI does the built-in commands itself.
        assert!(for_glide_itself("visa nummer", false, &cfg));
        assert!(!for_glide_itself("öppna anteckningar", false, &cfg));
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
                join: tokio::spawn(async move {
                    let _guard = guard;
                    until_cancelled(&cancel).await;
                }),
            }
        };
        let mut active = Some(task(cancel.clone()));
        end_stopped_task(&mut active, &cancel).await;
        assert!(active.is_some(), "nobody pressed Stop");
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
    }
}
