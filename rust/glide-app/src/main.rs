#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_io;
mod config;
mod desktop;
mod draw;
mod executor;
mod google;
mod live;
#[cfg(test)]
mod made_up;
mod overlay;
mod person;
#[cfg(test)]
mod scenes;
mod servers;
mod steps;
mod theme;

use glide_core::lang::t;
use glide_core::tf;
use crate::config::{
    AppConfig, CursorSpeed, Language, OverlayStyle, ReviewMode, ToShow, GEMINI_LIVE_VOICES, KEY_PAGE,
};
use crate::executor::{AppCommand, ApprovalPrompt, RuntimeHandle, UiEvent};
use crate::steps::{window_in_use, Ui};
use crate::theme::{
    text_line, BEACON,
    apply_theme, circle_button, decode_app_icon, draw_beacon_spinner, draw_chevron,
    draw_close_icon, draw_mic_icon, draw_mic_off_icon, draw_sail_logo, draw_sea_chart_bg, draw_sea_swell,
    draw_sliders_icon, font_mono, font_regular, font_semibold, link_button, primary_button,
    quiet_button, radio_choice_row, segmented_row, settings_nav_row, settings_toggle_row, stop_square_button,
    WaveMode, CHOICE_H, FILL, FILL_HOVER, LINE, OK, PORT, RADIUS_CARD,
    RADIUS_CONTROL, RADIUS_TILE, SEA, STOP, SURFACE_TOP, TEXT, TEXT_2, TEXT_3, WARN,
    WELL,
};
use eframe::egui;
use egui::{vec2, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke};
use glide_core::system::MonitorRect;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const BAR_IDLE_W: f32 = 284.0;
/// While Glide listens, there is room for the wave and the microphone's own button.
const BAR_LISTEN_W: f32 = 324.0;
const BAR_TYPING_W: f32 = 368.0;
const BAR_SHEET_W: f32 = 392.0;
const BAR_H: f32 = 46.0;
/// Under the bar: the line to write on while Glide works, or what is too long for the bar.
const WRITE_H: f32 = 42.0;
/// What the sail, the wave, the microphone and Stop take of the bar while Glide listens.
const BESIDE_WORDS: f32 = 178.0;
/// How far from the right end of the bar the middle of the microphone's button is, beside Stop.
const MIC_FROM_RIGHT: f32 = 63.0;
/// How often a hidden Glide draws, to remember which window the person uses. Ten times
/// as often takes over one percent of a processor core.
const CONCEALED_FRAME: Duration = Duration::from_secs(1);
/// Holding the shortcut this long means talking, not opening or hiding.
const HOLD_TO_TALK: Duration = Duration::from_millis(350);
/// Nobody talks longer than this, so a lost key release can't keep the microphone on.
const LONGEST_TALK: Duration = Duration::from_secs(60);
const SETUP_W: f32 = 600.0;
const SETUP_H: f32 = 436.0;
/// How long a short text about what was heard or done stands in the line while Glide listens.
const STATUS_SHOWN: Duration = Duration::from_secs(3);
const APPROVAL_SETTLE_MS: u64 = 400;
const APPROVAL_TIMEOUT_SECS: f32 = 24.0;

/// The id of the line to write on.
const PROMPT: &str = "prompt";

const HOTKEY_CHOICES: [&str; 3] = ["Ctrl+Space", "Alt+Space", "Ctrl+Shift+Space"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveView {
    Bar,
    Reply,
    Approval,
    SettingsRoot,
    SettingsKey,
    SettingsVoice,
    SettingsAskBefore,
    SettingsScreen,
    SettingsShortcut,
    SettingsMore,
    SetupWelcome,
    SetupKey,
    SetupMic,
    SetupTry,
}

/// What the bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarMode {
    Idle,
    /// The microphone is on. What Glide says stands in the line to write on.
    Listening,
    /// A status, Stop and a line to write on.
    Busy,
}

fn bar_mode(wave: WaveMode, mic_active: bool) -> BarMode {
    match wave {
        WaveMode::Thinking | WaveMode::Acting => BarMode::Busy,
        _ if mic_active => BarMode::Listening,
        WaveMode::Speaking => BarMode::Busy,
        _ => BarMode::Idle,
    }
}

/// The microphone test in setup.
enum MicTest {
    Off,
    Listening(Instant),
    /// Being turned into text.
    Working,
    Done(Result<String, String>),
}

/// How one of the two things to try in setup went.
#[derive(Clone, PartialEq, Eq)]
enum Tried {
    No,
    Running,
    Worked,
    Failed(String),
}

/// The first things to say to Glide.
fn things_to_try() -> [&'static str; 2] {
    [
        t("Open Notepad", "Öppna Anteckningar"),
        t("Show numbers", "Visa nummer"),
    ]
}

/// A risky effect in words.
fn cost_name(kind: &str) -> &str {
    match kind {
        "pay" => t("pay", "betala"),
        "delete" => t("delete", "ta bort"),
        "run" => t("run a command", "köra kommando"),
        "send" => t("send", "skicka"),
        "move" => t("move", "flytta"),
        "agree" => t("agree", "godkänna"),
        "unknown" => t("can’t tell what it does", "oklart vad den gör"),
        other => other,
    }
}

struct PendingApproval {
    prompt: ApprovalPrompt,
    /// When the request was created (used for timeout and scroll salt).
    shown_at: Instant,
    /// First painted frame where the approval window is visible at full `BAR_SHEET_W` width (ASK-9).
    visible_since: Option<Instant>,
    /// Every word has been on screen, so it can be allowed (ASK-9).
    read: bool,
    /// They said yes aloud, which isn't enough (ASK-1).
    said_yes: bool,
}

impl PendingApproval {
    /// What will be done, one step to a line.
    fn detail(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        if !self.prompt.reason.is_empty() {
            lines.push(self.prompt.reason.clone());
        }
        lines.extend(self.prompt.items.iter().map(|i| match &i.cost_tag {
            Some(tag) => format!("{} [{}]", i.summary, cost_name(tag)),
            None => i.summary.clone(),
        }));
        lines.join("\n")
    }
}

/// How high the text of a question may be. Longer text scrolls.
fn approval_text_height(detail: &str) -> f32 {
    let lines: usize = detail
        .lines()
        .map(|l| l.chars().count().div_ceil(48).max(1))
        .sum();
    lines.clamp(1, 9) as f32 * 20.0
}

fn parse_hotkey(spec: &str) -> HotKey {
    let mut mods = Modifiers::empty();
    let mut code = Code::Space;
    for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" | "primary" => mods |= Modifiers::CONTROL,
            "alt" | "opt" | "option" => mods |= Modifiers::ALT,
            "shift" => mods |= Modifiers::SHIFT,
            "meta" | "win" | "super" => mods |= Modifiers::META,
            "space" => code = Code::Space,
            "enter" => code = Code::Enter,
            _ => {}
        }
    }
    if mods.is_empty() {
        mods = Modifiers::CONTROL;
    }
    HotKey::new(Some(mods), code)
}

/// Hands what happens outside the window to `update`, and asks for a frame so that it's
/// dealt with at once. A hidden Glide draws too seldom to look for it.
fn for_update<E: Send + 'static>(repaint: &Arc<dyn Fn() + Send + Sync>) -> (impl Fn(E) + Send + Sync, mpsc::Receiver<E>) {
    let ((tx, rx), repaint) = (mpsc::channel(), repaint.clone());
    let pass_on = move |event| {
        let _ = tx.send(event);
        repaint();
    };
    (pass_on, rx)
}

/// What the Glide that runs is known by (see `is_the_only_one`).
const ONLY_ONE: &str = "Glide by Neonex";

struct GlideApp {
    cfg: AppConfig,
    draft_cfg: AppConfig,
    draft_key_input: String,
    runtime: RuntimeHandle,
    ui_rx: mpsc::Receiver<UiEvent>,

    own_hwnd: u64,
    visible: bool,
    current_size: egui::Vec2,
    _tray: Option<TrayIcon>,
    tray_menu: Option<TrayMenu>,
    hotkey_mgr: Option<GlobalHotKeyManager>,
    active_hotkey: Option<HotKey>,
    hotkey_rx: mpsc::Receiver<GlobalHotKeyEvent>,
    menu_rx: mpsc::Receiver<MenuEvent>,
    tray_rx: mpsc::Receiver<TrayIconEvent>,
    /// When a click by the clock last showed or hid Glide.
    tray_clicked: Option<Instant>,
    /// Someone has started Glide although it runs.
    again_rx: mpsc::Receiver<()>,
    /// Where someone wants the window, and where it had to be to fit on the screen.
    moved: Option<(Pos2, Pos2)>,
    /// The shortcut is down since then.
    held_since: Option<Instant>,
    /// And has turned the microphone on.
    talking: bool,

    prompt_input: String,
    /// When someone last clicked in the line to write on, or brought Glide up to write.
    field_clicked: Option<Instant>,
    bar_hovered: bool,
    status_text: String,
    /// When the text last changed.
    status_since: Instant,
    wave_mode: WaveMode,
    mic_active: bool,
    numbers_count: usize,
    monitors: Vec<MonitorRect>,
    selected_screen: usize,
    mic_devices: Vec<String>,
    /// It only shows a page, and nothing is saved.
    is_preview: bool,

    view: ActiveView,
    reply_text: String,
    error_text: Option<String>,
    /// It came while a page of the settings was open.
    unseen_error: bool,
    /// A request that ended too early, and whether some of it was done.
    unfinished: Option<(String, bool)>,
    mic_test: MicTest,
    tried: [Tried; 2],
    /// What happened to the typed key.
    key_msg: Option<Result<String, String>>,
    pending_approval: Option<PendingApproval>,
}

struct TrayMenu {
    show: MenuItem,
    numbers: MenuItem,
    settings: MenuItem,
    quit: MenuItem,
}

impl TrayMenu {
    fn new() -> Self {
        let item = || MenuItem::new("", true, None);
        Self { show: item(), numbers: item(), settings: item(), quit: item() }
    }

    /// Write the texts in the chosen language.
    fn set_texts(&self, hotkey: &str) {
        self.show.set_text(tf!("Show / Hide Glide ({})", "Visa eller dölj Glide ({})", hotkey));
        self.numbers.set_text(t("Show / Hide Control Numbers", "Visa eller dölj nummer"));
        self.settings.set_text(t("Settings", "Inställningar"));
        self.quit.set_text(t("Quit Glide", "Avsluta Glide"));
    }
}

impl GlideApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        cfg: AppConfig,
        init_size: egui::Vec2,
        allow_capture: bool,
        start_view_override: Option<ActiveView>,
    ) -> Self {
        apply_theme(&cc.egui_ctx);

        let mut own_hwnd = 0u64;
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(wh) = cc.window_handle() {
                if let RawWindowHandle::Win32(h) = wh.as_raw() {
                    let raw = h.hwnd.get();
                    own_hwnd = raw as u64;
                    glide_core::system::apply_window_chrome(raw);
                    if !allow_capture {
                        glide_core::system::exclude_window_from_capture(raw);
                    }
                }
            }
        }

        let (ui_tx, ui_rx) = mpsc::channel();
        let ctx_repaint = cc.egui_ctx.clone();
        let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            ctx_repaint.request_repaint();
        });
        let runtime = executor::spawn_runtime(cfg.clone(), Default::default(), Ui::new(ui_tx, repaint.clone()), allow_capture);

        // System tray
        let mut tray = None;
        let mut tray_menu = None;
        if let Some((rgba, w, h)) = decode_app_icon() {
            if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, w, h) {
                let menu = Menu::new();
                let items = TrayMenu::new();
                items.set_texts(&cfg.hotkey);
                let _ = menu.append(&items.show);
                let _ = menu.append(&items.numbers);
                let _ = menu.append(&items.settings);
                let _ = menu.append(&items.quit);
                tray_menu = Some(items);
                if let Ok(t) = TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    // That click shows or hides Glide.
                    .with_menu_on_left_click(false)
                    .with_tooltip(format!("Glide {}", env!("CARGO_PKG_VERSION")))
                    .with_icon(icon)
                    .build()
                {
                    tray = Some(t);
                }
            }
        }

        let (on_menu, menu_rx) = for_update(&repaint);
        MenuEvent::set_event_handler(Some(on_menu));
        let (on_tray, tray_rx) = for_update(&repaint);
        TrayIconEvent::set_event_handler(Some(on_tray));

        // Global hotkey. The runtime hears of it at once, so holding it to talk
        // isn't mistaken for the person taking over the keyboard.
        let (on_hotkey, hotkey_rx) = for_update(&repaint);
        let person = runtime.person.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
            // `let_go_of_shortcut` takes it back.
            if ev.state == HotKeyState::Pressed {
                person.shortcut.store(true, Ordering::SeqCst);
                glide_core::system::pressed_for_glide();
            }
            on_hotkey(ev);
        }));
        let hotkey_mgr = GlobalHotKeyManager::new().ok();
        let hk = parse_hotkey(&cfg.hotkey);
        let active_hotkey = hotkey_mgr.as_ref().filter(|mgr| mgr.register(hk).is_ok()).map(|_| hk);
        let (on_again, again_rx) = for_update(&repaint);
        glide_core::system::when_started_again(ONLY_ONE, move || on_again(()));

        let initial_view = start_view_override.unwrap_or_else(|| {
            if cfg.needs_setup() {
                // Someone who used another AI already knows Glide.
                if cfg.must_choose {
                    ActiveView::SetupKey
                } else {
                    ActiveView::SetupWelcome
                }
            } else {
                ActiveView::Bar
            }
        });

        let monitors = glide_core::system::enum_monitors();
        let selected_screen = cfg.screen_index.min(monitors.len().saturating_sub(1));
        let mic_devices = audio_io::list_input_devices();
        let taken = (active_hotkey.is_none() && start_view_override.is_none()).then(|| shortcut_is_taken(&cfg.hotkey));
        let load_note = cfg.load_note.clone().or(taken);
        let initial_view = match initial_view {
            ActiveView::Bar if load_note.is_some() => ActiveView::Reply,
            view => view,
        };

        Self {
            own_hwnd,
            current_size: init_size,
            _tray: tray,
            tray_menu,
            hotkey_mgr,
            active_hotkey,
            hotkey_rx,
            menu_rx,
            tray_rx,
            again_rx,
            monitors,
            selected_screen,
            mic_devices,
            is_preview: start_view_override.is_some(),
            error_text: load_note,
            ..Self::bare(cfg, runtime, ui_rx, initial_view)
        }
    }

    /// Everything but the window, the tray and what is on this PC.
    fn bare(cfg: AppConfig, runtime: RuntimeHandle, ui_rx: mpsc::Receiver<UiEvent>, view: ActiveView) -> Self {
        Self {
            draft_cfg: cfg.clone(),
            draft_key_input: String::new(),
            cfg,
            runtime,
            ui_rx,
            own_hwnd: 0,
            visible: true,
            current_size: vec2(BAR_IDLE_W, BAR_H),
            _tray: None,
            tray_menu: None,
            hotkey_mgr: None,
            active_hotkey: None,
            hotkey_rx: mpsc::channel().1,
            menu_rx: mpsc::channel().1,
            tray_rx: mpsc::channel().1,
            tray_clicked: None,
            again_rx: mpsc::channel().1,
            moved: None,
            held_since: None,
            talking: false,
            prompt_input: String::new(),
            field_clicked: None,
            bar_hovered: false,
            status_text: t("Ready", "Redo").to_string(),
            status_since: Instant::now(),
            wave_mode: WaveMode::Idle,
            mic_active: false,
            numbers_count: 0,
            monitors: Vec::new(),
            selected_screen: 0,
            mic_devices: Vec::new(),
            is_preview: false,
            view,
            reply_text: String::new(),
            error_text: None,
            unseen_error: false,
            unfinished: None,
            mic_test: MicTest::Off,
            tried: [Tried::No, Tried::No],
            key_msg: None,
            pending_approval: None,
        }
    }

    /// What leaves the PC, on the pages where someone gives a key.
    fn what_google_gets(&self) -> &'static str {
        // Nobody has been told about all of them before this, and from here on it does.
        match self.monitors.len() > 1 && self.cfg.follow_screen && self.cfg.all_screens != Some(false) {
            true => t(
                "While you talk to Glide, Google gets your voice and pictures of all your screens. When you write, it gets your words and the pictures, and new ones after each step.",
                "Medan du pratar med Glide får Google din röst och bilder av alla dina skärmar. När du skriver får den orden och bilderna, och nya efter varje steg.",
            ),
            false => t(
                "While you talk to Glide, Google gets your voice and pictures of the screen. When you write, it gets your words and a picture, and a new one after each step.",
                "Medan du pratar med Glide får Google din röst och bilder av skärmen. När du skriver får den orden och en bild, och en ny efter varje steg.",
            ),
        }
    }

    /// The person has chosen what to show the AI, or knows what it gets to see.
    fn shows_the_ai(&mut self, to_show: ToShow) {
        for cfg in [&mut self.cfg, &mut self.draft_cfg] {
            cfg.choose(to_show, self.monitors.len());
        }
        let _ = self.runtime.cmd_tx.send(AppCommand::SelectScreen(to_show));
    }

    /// Someone who used Glide before it showed all screens, or who has got one more since then, hears
    /// of it once. Until they have, Google only sees the one in use.
    fn tells_about_all_screens(&mut self) {
        let is_new = self.monitors.len() > 1 && self.cfg.follow_screen && self.cfg.all_screens.is_none();
        // Someone who holds the shortcut is about to talk, and the first answer would take it away.
        let is_seen = self.visible && self.view == ActiveView::Bar && self.mode() == BarMode::Idle && self.held_since.is_none();
        if !is_new || !is_seen || self.is_preview || self.cfg.ready_key().is_err() {
            return;
        }
        self.reply_text = t(
            "From now on, Google sees all your screens while you use Glide, and not only the one you work on. You can change that in Settings → Screen.",
            "Från och med nu ser Google alla dina skärmar när du använder Glide, inte bara den du arbetar på. Du kan ändra det i Inställningar → Skärm.",
        )
        .to_string();
        self.view = ActiveView::Reply;
        self.shows_the_ai(ToShow::All);
    }

    fn save_config_now(&mut self) {
        if self.is_preview {
            return;
        }
        let hk_changed = self.draft_cfg.hotkey != self.cfg.hotkey;
        self.cfg = self.draft_cfg.clone();
        if hk_changed {
            let hk = self.cfg.hotkey.clone();
            self.update_global_hotkey(&hk);
        }
        glide_core::lang::set_swedish(self.cfg.shows_swedish());
        if let Some(menu) = &self.tray_menu {
            menu.set_texts(&self.cfg.hotkey);
        }
        let _ = self
            .runtime
            .cmd_tx
            .send(AppCommand::UpdateConfig(self.cfg.clone()));
    }

    fn update_global_hotkey(&mut self, new_spec: &str) {
        self.runtime.person.shortcut.store(false, Ordering::SeqCst);
        self.held_since = None;
        if let Some(ref mgr) = self.hotkey_mgr {
            if let Some(old) = self.active_hotkey.take() {
                let _ = mgr.unregister(old);
            }
            let hk = parse_hotkey(new_spec);
            if mgr.register(hk).is_ok() {
                self.active_hotkey = Some(hk);
            } else if self.view != ActiveView::SettingsShortcut {
                // That page says so itself.
                self.shows_error(shortcut_is_taken(new_spec));
            }
        }
    }

    /// Show what went wrong, now or when the page that is open has been left.
    fn shows_error(&mut self, why: String) {
        self.error_text = Some(why);
        match self.view {
            ActiveView::Bar => self.view = ActiveView::Reply,
            ActiveView::Reply | ActiveView::Approval => {}
            _ => self.unseen_error = true,
        }
    }

    /// Back to the bar, or to what has gone wrong meanwhile.
    fn leave_page(&mut self) {
        self.keep_instructions();
        self.draft_key_input.clear();
        // It may have been about something that has worked since then.
        let unseen = std::mem::take(&mut self.unseen_error) && self.error_text.is_some();
        self.view = if unseen { ActiveView::Reply } else { ActiveView::Bar };
    }

    /// Save the person's own instructions, however they leave the page with them.
    fn keep_instructions(&mut self) {
        if self.draft_cfg.instructions != self.cfg.instructions {
            self.save_config_now();
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.ui_rx.try_recv() {
            match ev {
                UiEvent::Status { text, wave } => {
                    if self.status_text != text {
                        self.status_text = text;
                        self.status_since = Instant::now();
                    }
                    self.wave_mode = wave;
                }
                UiEvent::ReplyReset => {
                    self.reply_text.clear();
                    self.error_text = None;
                    self.unfinished = None;
                }
                UiEvent::ReplyDelta(delta) => {
                    self.reply_text.push_str(&delta);
                    if !matches!(self.view, ActiveView::Approval | ActiveView::SetupTry) {
                        self.view = ActiveView::Reply;
                    }
                }
                UiEvent::ReplyComplete(full) => {
                    if !full.trim().is_empty() {
                        self.reply_text = full;
                        if self.view != ActiveView::SetupTry {
                            self.view = ActiveView::Reply;
                        }
                    }
                    self.error_text = None;
                    if let Some(tried) = self.tried.iter_mut().find(|t| **t == Tried::Running) {
                        *tried = Tried::Worked;
                    }
                }
                UiEvent::Unfinished { request, begun } => {
                    self.unfinished = Some((request, begun));
                }
                UiEvent::Heard(result) => {
                    self.mic_test = MicTest::Done(result);
                }
                UiEvent::Error(msg) => {
                    if let Some(tried) = self.tried.iter_mut().find(|t| **t == Tried::Running) {
                        *tried = Tried::Failed(msg.clone());
                    }
                    self.shows_error(msg);
                }
                UiEvent::ApprovalNeeded(prompt) => {
                    // A question nobody can see would only count as a no.
                    self.come_up();
                    if let Some(prev) = self.pending_approval.take() {
                        let _ = prev.prompt.reply.send(false);
                    }
                    self.pending_approval = Some(PendingApproval {
                        prompt,
                        shown_at: Instant::now(),
                        visible_since: None,
                        read: false,
                        said_yes: false,
                    });
                    self.view = ActiveView::Approval;
                }
                UiEvent::SaidYes => {
                    if let Some(pending) = &mut self.pending_approval {
                        pending.said_yes = true;
                    }
                }
                UiEvent::MicState(on) => {
                    self.mic_active = on;
                    if !on && matches!(self.mic_test, MicTest::Listening(_)) {
                        self.mic_test = MicTest::Working;
                    }
                    if on {
                        // Someone who talks isn't about to write, so no step waits for that.
                        self.field_clicked = None;
                        // An earlier failure no longer applies.
                        self.error_text = None;
                        if self.view == ActiveView::Reply && self.reply_text.is_empty() {
                            self.view = ActiveView::Bar;
                        }
                    }
                }
                UiEvent::NumbersActive(count) => {
                    self.numbers_count = count;
                }
                UiEvent::MonitorsUpdated(mons, idx) => {
                    // Where Glide looks now, which the AI may change. The person's own
                    // choice is only made in Settings.
                    self.monitors = mons;
                    self.selected_screen = idx;
                }
                UiEvent::KeyChecked(result) => {
                    self.key_msg = Some(result);
                }
                UiEvent::DiagnosticReport(report) => {
                    self.reply_text = report;
                    self.error_text = None;
                    self.view = ActiveView::Reply;
                }
            }
        }
    }

    fn poll_system_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.menu_rx.try_recv() {
            let Some(menu) = &self.tray_menu else {
                continue;
            };
            if menu.show.id() == &ev.id {
                self.toggle_visibility(ctx);
            } else if menu.numbers.id() == &ev.id {
                let _ = self.runtime.cmd_tx.send(AppCommand::ToggleNumbers);
            } else if menu.settings.id() == &ev.id {
                self.show_window(ctx);
                self.open_settings();
            } else if menu.quit.id() == &ev.id {
                let _ = self.runtime.cmd_tx.send(AppCommand::Shutdown);
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }

        while let Ok(ev) = self.tray_rx.try_recv() {
            // Many click twice there, and mean the same as with one click.
            const TWICE: Duration = Duration::from_millis(500);
            let clicked = matches!(ev, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. });
            if clicked && !self.tray_clicked.is_some_and(|at| at.elapsed() < TWICE) {
                self.tray_clicked = Some(Instant::now());
                self.toggle_visibility(ctx);
            }
        }
        if self.again_rx.try_iter().count() > 0 {
            self.show_window(ctx);
        }

        let active_hk_id = self.active_hotkey.map(|h| h.id());
        while let Ok(ev) = self.hotkey_rx.try_recv() {
            match ev.state {
                HotKeyState::Pressed if active_hk_id == Some(ev.id) => {
                    self.held_since = Some(Instant::now());
                }
                HotKeyState::Released => self.let_go_of_shortcut(ctx),
                _ => {}
            }
        }
        if let Some(since) = self.held_since {
            if since.elapsed() >= LONGEST_TALK {
                self.let_go_of_shortcut(ctx);
            } else if !self.talking && since.elapsed() >= HOLD_TO_TALK {
                self.talking = true;
                if !self.mic_active {
                    self.come_up();
                    let _ = self.runtime.cmd_tx.send(AppCommand::Talk(true));
                }
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// A tap opens or hides Glide. After a hold, the sentence is finished.
    fn let_go_of_shortcut(&mut self, ctx: &egui::Context) {
        if self.held_since.take().is_some() {
            if std::mem::take(&mut self.talking) {
                let _ = self.runtime.cmd_tx.send(AppCommand::Talk(false));
            } else {
                self.toggle_visibility(ctx);
            }
        }
        // Last, or Glide goes on with its steps before it knows that someone wants to write.
        self.runtime.person.shortcut.store(false, Ordering::SeqCst);
    }

    /// Come up without taking the keyboard from the app in front.
    fn come_up(&mut self) {
        if !self.visible {
            self.visible = true;
            glide_core::system::conceal(self.own_hwnd, false);
        }
    }

    fn toggle_visibility(&mut self, ctx: &egui::Context) {
        if !self.visible {
            self.show_window(ctx);
            return;
        }
        self.visible = false;
        self.runtime.person.writing.store(false, Ordering::SeqCst);
        glide_core::system::conceal(self.own_hwnd, true);
        self.give_keyboard_back();
    }

    /// Let the person go on in the window they use. After a click by the clock, the taskbar
    /// has the keyboard, or a hidden window that Glide's menu belongs to.
    fn give_keyboard_back(&self) {
        glide_core::system::focus_window(window_in_use(&Default::default(), &self.runtime.last_target_hwnd));
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.come_up();
        ctx.memory_mut(|m| m.request_focus(egui::Id::new(PROMPT)));
        // Glide waits from now on, although the window takes a moment to come in front.
        self.field_clicked = Some(Instant::now());
        self.runtime.person.writing.store(true, Ordering::SeqCst);
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn open_settings(&mut self) {
        self.keep_instructions();
        self.draft_cfg = self.cfg.clone();
        self.draft_key_input.clear();
        self.key_msg = None;
        self.mic_devices = audio_io::list_input_devices();
        self.view = ActiveView::SettingsRoot;
    }

    fn submit_prompt(&mut self) {
        let text = self.prompt_input.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.prompt_input.clear();
        self.send_request(AppCommand::SendPrompt(text));
    }

    fn send_request(&mut self, request: AppCommand) {
        self.error_text = None;
        self.unfinished = None;
        self.field_clicked = None;
        // Tell first, so Glide doesn't take another step before it has read this.
        let person = &self.runtime.person;
        if self.mode() != BarMode::Idle {
            person.new_words.store(true, Ordering::SeqCst);
        }
        person.writing.store(false, Ordering::SeqCst);
        let _ = self.runtime.cmd_tx.send(request);
    }

    /// End the task, the microphone and the conversation.
    fn stop(&self) {
        self.runtime.cancel_flag.store(true, Ordering::SeqCst);
        let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
    }

    fn resolve_approval(&mut self, allow: bool) {
        if let Some(pending) = self.pending_approval.take() {
            let _ = pending.prompt.reply.send(allow);
        }
        self.view = if !self.reply_text.is_empty() || self.error_text.is_some() {
            ActiveView::Reply
        } else {
            ActiveView::Bar
        };
    }

    /// What the bar shows now.
    fn mode(&self) -> BarMode {
        bar_mode(self.wave_mode, self.mic_active)
    }

    /// While Glide listens, what it says stands in the line to write on. What is too
    /// long for that, such as why it didn't click, gets a row of its own.
    fn says_too_much(&self, ctx: &egui::Context) -> bool {
        let bar = if self.view == ActiveView::Bar { BAR_LISTEN_W } else { BAR_SHEET_W };
        self.mode() == BarMode::Listening
            && ctx.fonts(|f| f.layout_no_wrap(self.status_text.clone(), font_regular(14.5), TEXT).size().x) > bar - BESIDE_WORDS
    }

    fn is_busy(&self) -> bool {
        matches!(
            self.wave_mode,
            WaveMode::Thinking | WaveMode::Acting | WaveMode::Speaking
        )
    }

    fn desired_size(&self, ctx: &egui::Context) -> egui::Vec2 {
        if let (ActiveView::Approval, Some(pending)) = (self.view, &self.pending_approval) {
            return vec2(BAR_SHEET_W, 188.0 + approval_text_height(&pending.detail()));
        }
        let mut size = compute_window_size(
            self.view,
            self.mode() == BarMode::Busy || self.says_too_much(ctx),
            !self.prompt_input.is_empty() || self.numbers_count > 0,
            self.reply_text.len(),
            self.error_text.is_some(),
            self.unfinished.is_some(),
        );
        if self.view == ActiveView::SettingsScreen {
            // A row for each one. There is room for two.
            size.y += CHOICE_H * self.monitors.len().saturating_sub(2) as f32;
        }
        let listens = self.view == ActiveView::Bar && self.mode() == BarMode::Listening;
        vec2(if listens { size.x.max(BAR_LISTEN_W) } else { size.x }, size.y)
    }

    fn sync_window_geometry(&mut self, ctx: &egui::Context) {
        let target = self.desired_size(ctx);
        let change = target - self.current_size;
        if change.x.abs() <= 1.0 && change.y.abs() <= 1.0 {
            return;
        }
        self.current_size = target;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
        let Some(now) = ctx.input(|i| i.viewport().outer_rect).map(|r| r.min) else { return };
        // Its middle stays where someone has put it, also after it has had to move aside.
        let theirs = self.moved.filter(|(_, moved)| moved.distance(now) < 3.0).map_or(now, |(theirs, _)| theirs);
        let theirs = Pos2::new(theirs.x - change.x * 0.5, theirs.y);
        let place = on_the_screen(Rect::from_min_size(theirs, target), ctx.pixels_per_point(), &self.monitors);
        self.moved = Some((theirs, place));
        if place.distance(now) > 0.5 {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(place));
        }
    }

    // ========================================================================
    // The Floating Bar
    // ========================================================================
    fn draw_bar_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, sheet_open: bool) {
        let (bar_rect, bar_resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), BAR_H), Sense::hover());
        self.bar_hovered = bar_resp.hovered() || ui.rect_contains_pointer(bar_rect);

        // Make dragging anywhere on empty bar space move the window smoothly
        let drag_zone = Rect::from_min_size(bar_rect.min, vec2(44.0, BAR_H));
        let drag_resp = ui.interact(drag_zone, ui.id().with("bar_drag"), Sense::drag());
        if drag_resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // Sail logo on the left (24×24 inside 44px strip)
        let logo_rect = Rect::from_center_size(
            Pos2::new(bar_rect.left() + 24.0, bar_rect.center().y),
            vec2(24.0, 24.0),
        );
        draw_sail_logo(ui.painter(), logo_rect);

        let mode = self.mode();
        let time = ui.input(|i| i.time);

        if self.view == ActiveView::Approval {
            // Top strip: Sail + "Waiting for you" + mini swell + port-red Stop
            ui.painter().text(
                Pos2::new(bar_rect.left() + 48.0, bar_rect.center().y),
                Align2::LEFT_CENTER,
                t("Waiting for you", "Väntar på dig"),
                font_regular(14.5),
                TEXT,
            );
            let mini_wave = Rect::from_min_size(
                Pos2::new(bar_rect.right() - 102.0, bar_rect.center().y - 10.0),
                vec2(52.0, 20.0),
            );
            draw_sea_swell(ui.painter(), mini_wave, time, 0.25, false);

            let stop_rect = Rect::from_center_size(
                Pos2::new(bar_rect.right() - 23.0, bar_rect.center().y),
                vec2(30.0, 30.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(stop_rect));
            if stop_square_button(&mut child, t("Stop", "Stopp")).clicked() {
                self.stop();
                self.resolve_approval(false);
            }
            return;
        }

        // The line to write on, up to what stands at the right end of the bar.
        let line = |right: f32| {
            Rect::from_min_max(
                Pos2::new(bar_rect.left() + 44.0, bar_rect.top() + 9.0),
                Pos2::new(right, bar_rect.bottom() - 9.0),
            )
        };

        if mode == BarMode::Listening {
            // Listening: Sail + the line to write on + small sea swell + microphone + port-red Stop square.
            let wave_rect = Rect::from_min_max(
                Pos2::new(bar_rect.right() - 128.0, bar_rect.top() + 8.0),
                Pos2::new(bar_rect.right() - 88.0, bar_rect.bottom() - 8.0),
            );
            let level = f32::from_bits(self.runtime.audio_level.load(Ordering::Relaxed));
            draw_sea_swell(ui.painter(), wave_rect, time, level, true);

            let stop_rect = Rect::from_center_size(
                Pos2::new(bar_rect.right() - 23.0, bar_rect.center().y),
                vec2(30.0, 30.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(stop_rect));
            if stop_square_button(&mut child, t("Stop listening (Esc)", "Sluta lyssna (Esc)")).clicked() {
                self.stop();
            }
            // After Stop, which Tab gets to first.
            self.draw_mic_switch(ui, bar_rect);

            // What Glide heard, or why something wasn't done, is shown for a while first.
            let below = self.says_too_much(ctx);
            let says = !below && self.status_since.elapsed() < STATUS_SHOWN;
            let hint = if says { self.status_text.clone() } else { executor::listening().to_string() };
            self.draw_prompt(ui, line(wave_rect.left() + 2.0), &hint);
            if below {
                self.draw_status_row(ui);
            }
            return;
        }

        if mode == BarMode::Busy {
            // Working: Sail + short status phrase + microphone in a beacon-teal arc spinner + port-red Stop
            text_line(
                ui.painter(),
                Pos2::new(bar_rect.left() + 48.0, bar_rect.center().y),
                Align2::LEFT_CENTER,
                &self.status_text,
                font_regular(14.5),
                TEXT,
                bar_rect.width() - 48.0 - 90.0,
            );
            draw_beacon_spinner(
                ui.painter(),
                Pos2::new(bar_rect.right() - MIC_FROM_RIGHT, bar_rect.center().y),
                18.0,
                time,
            );
            let stop_rect = Rect::from_center_size(
                Pos2::new(bar_rect.right() - 23.0, bar_rect.center().y),
                vec2(30.0, 30.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(stop_rect));
            if stop_square_button(&mut child, t("Stop (Esc)", "Stopp (Esc)")).clicked() {
                self.stop();
            }
            self.draw_mic_switch(ui, bar_rect);
            self.draw_write_line(ui);
            return;
        }

        // Idle / Typing / Reply / SettingsRoot: borderless flat input + optional Sliders/× circle + Sea-blue Mic circle
        let show_aux = sheet_open || self.bar_hovered || !self.prompt_input.is_empty();
        let right_pad = if show_aux { 82.0 } else { 46.0 };
        let hint = if self.numbers_count > 0 {
            t("Say or type “click 1”...", "Säg eller skriv ”klicka 1”...")
        } else if sheet_open && self.view == ActiveView::Reply {
            t("Ask a follow-up...", "Ställ en följdfråga...")
        } else {
            t("Ask Glide...", "Fråga Glide...")
        };

        self.draw_prompt(ui, line(bar_rect.right() - right_pad), hint);

        // Secondary circular button (Sliders when on bar, × when Reply or SettingsRoot is open)
        if show_aux {
            let aux_rect = Rect::from_center_size(
                Pos2::new(bar_rect.right() - 60.0, bar_rect.center().y),
                vec2(30.0, 30.0),
            );
            let mut aux_ui = ui.new_child(egui::UiBuilder::new().max_rect(aux_rect));
            if sheet_open {
                if circle_button(&mut aux_ui, 30.0, FILL, FILL_HOVER, t("Close", "Stäng"), |p, c| {
                    draw_close_icon(p, c, 20.0, TEXT);
                })
                .clicked()
                {
                    self.leave_page();
                }
            } else if circle_button(&mut aux_ui, 30.0, FILL, FILL_HOVER, t("Settings", "Inställningar"), |p, c| {
                draw_sliders_icon(p, c, 20.0, TEXT);
            })
            .clicked()
            {
                self.open_settings();
            }
        }

        // Primary circular sea-blue Mic button
        let mic_rect = Rect::from_center_size(
            Pos2::new(bar_rect.right() - 23.0, bar_rect.center().y),
            vec2(30.0, 30.0),
        );
        let mut mic_ui = ui.new_child(egui::UiBuilder::new().max_rect(mic_rect));
        if circle_button(
            &mut mic_ui,
            30.0,
            SEA,
            Color32::from_rgb(56, 160, 192),
            t("Talk to Glide", "Prata med Glide"),
            |p, c| {
                draw_mic_icon(p, c, 18.0, TEXT);
            },
        )
        .clicked()
        {
            let _ = self.runtime.cmd_tx.send(AppCommand::ToggleMic);
        }
    }

    /// Turns the microphone on and off while Glide listens or works, and what it does goes on.
    /// Stop ends it all.
    fn draw_mic_switch(&self, ui: &mut egui::Ui, bar: Rect) {
        let place = Rect::from_center_size(Pos2::new(bar.right() - MIC_FROM_RIGHT, bar.center().y), vec2(30.0, 30.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(place));
        let tip = match self.mic_active {
            true => t("Turn off the microphone (Ctrl+D)", "Stäng av mikrofonen (Ctrl+D)"),
            false => t("Turn on the microphone (Ctrl+D)", "Slå på mikrofonen (Ctrl+D)"),
        };
        let switch = circle_button(&mut child, 30.0, FILL, FILL_HOVER, tip, |p, c| match self.mic_active {
            true => draw_mic_icon(p, c, 18.0, TEXT),
            false => draw_mic_off_icon(p, c, 18.0, TEXT_3, SURFACE_TOP),
        });
        if switch.clicked() {
            let _ = self.runtime.cmd_tx.send(AppCommand::ToggleMic);
        }
    }

    /// Whether someone has just pressed Ctrl+D, and doesn't only hold it down.
    fn switches_mic(&self, ctx: &egui::Context) -> bool {
        let is_it = |event: &egui::Event| {
            matches!(event, egui::Event::Key { key: egui::Key::D, pressed: true, repeat: false, modifiers, .. } if modifiers.command)
        };
        matches!(self.view, ActiveView::Bar | ActiveView::Reply) && ctx.input(|i| i.events.iter().any(is_it))
    }

    /// The line to write on. It has the same id in every bar. egui gives the others theirs
    /// in the order they are drawn, so when the bar changed in the middle of a word, the
    /// keyboard went to a button, and the next space pressed it.
    fn draw_prompt(&mut self, ui: &mut egui::Ui, area: Rect, hint: &str) {
        let (id, font) = (egui::Id::new(PROMPT), font_regular(14.5));
        // Whatever someone writes ends up here, unless they have gone to a button with Tab.
        if ui.memory(|m| m.focused().is_none()) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let mut line = ui.new_child(egui::UiBuilder::new().max_rect(area));
        let resp = line.add(
            egui::TextEdit::singleline(&mut self.prompt_input)
                .id(id)
                .frame(false)
                .font(font.clone())
                .text_color(TEXT)
                .hint_text(egui::RichText::new(hint).color(TEXT_3).font(font))
                .desired_width(area.width()),
        );
        // As soon as the button goes down, or Glide's next step takes the keyboard back.
        if resp.is_pointer_button_down_on() {
            self.field_clicked = Some(Instant::now());
        }
        // A space by itself comes from the shortcut, when Ctrl is let go first.
        if self.prompt_input.trim().is_empty() {
            self.prompt_input.clear();
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.submit_prompt();
            resp.request_focus();
        }
    }

    /// What Glide says when that is too long for the bar.
    fn draw_status_row(&self, ui: &mut egui::Ui) {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), WRITE_H), Sense::hover());
        let mut text = egui::text::LayoutJob::simple(self.status_text.clone(), font_regular(14.5), TEXT, row.width() - 32.0);
        text.wrap.max_rows = 2;
        let text = ui.painter().layout_job(text);
        let place = Align2::LEFT_CENTER.anchor_size(Pos2::new(row.left() + 16.0, row.top() + 15.0), text.size());
        ui.painter().galley(place.min, text, TEXT);
    }

    /// A line to change or add something while Glide works.
    fn draw_write_line(&mut self, ui: &mut egui::Ui) {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), WRITE_H), Sense::hover());
        let well = Rect::from_min_max(
            Pos2::new(row.left() + 14.0, row.top()),
            Pos2::new(row.right() - 14.0, row.bottom() - 10.0),
        );
        ui.painter().rect_filled(well, CornerRadius::same(RADIUS_TILE), WELL);
        let hint = t("Add or change something...", "Lägg till eller ändra något...");
        self.draw_prompt(ui, well.shrink2(vec2(10.0, 4.5)), hint);
    }

    // ========================================================================
    // Reply Sheet
    // ========================================================================
    fn draw_reply_sheet(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_bar_header(ui, ctx, true);
        let y = ui.cursor().top();
        ui.painter().line_segment(
            [Pos2::new(16.0, y), Pos2::new(BAR_SHEET_W - 16.0, y)],
            Stroke::new(1.0_f32, LINE),
        );

        let mut go_on = false;
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                if let Some(ref err) = self.error_text {
                    ui.label(egui::RichText::new(err).color(STOP).font(font_regular(14.5)));
                    if let Some((_, begun)) = &self.unfinished {
                        ui.add_space(8.0);
                        let label = if *begun {
                            t("Continue", "Fortsätt")
                        } else {
                            t("Try again", "Försök igen")
                        };
                        go_on = primary_button(ui, label, vec2(110.0, 32.0), true).clicked();
                    }
                    if !self.reply_text.is_empty() {
                        ui.add_space(6.0);
                    }
                }
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        if !self.reply_text.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&self.reply_text)
                                        .color(TEXT)
                                        .font(font_regular(15.0)),
                                )
                                .wrap()
                                .selectable(true),
                            );
                        }
                    });
            });
        if go_on {
            if let Some((request, begun)) = self.unfinished.take() {
                self.send_request(if begun {
                    AppCommand::Continue(request)
                } else {
                    AppCommand::SendPrompt(request)
                });
            }
        }
    }

    // ========================================================================
    // Approval Sheet
    // ========================================================================
    fn draw_approval_sheet(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let vp_w = ctx.input(|i| i.screen_rect().width());
        let width_ok = (vp_w - BAR_SHEET_W).abs() <= 2.0;
        let visible_now = self.visible && width_ok;
        let Some(ref mut pending) = self.pending_approval else {
            self.view = ActiveView::Bar;
            return;
        };
        if !width_ok {
            // Do not keep scroll-read or settle state from a wider layout (e.g. Setup 600px -> 392px).
            pending.read = false;
            pending.visible_since = None;
        } else if visible_now && pending.visible_since.is_none() {
            pending.visible_since = Some(Instant::now());
        }

        let elapsed = pending.shown_at.elapsed();
        let remaining = (APPROVAL_TIMEOUT_SECS - elapsed.as_secs_f32()).max(0.0);
        if remaining <= 0.0 {
            self.resolve_approval(false);
            return;
        }
        let settled = visible_now
            && pending
                .visible_since
                .is_some_and(|at| at.elapsed() >= Duration::from_millis(APPROVAL_SETTLE_MS));
        let (read, said_yes) = (pending.read, pending.said_yes);
        // Someone pressed Stop in the meantime.
        if pending.prompt.reply.is_closed() {
            self.resolve_approval(false);
            return;
        }

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.resolve_approval(false);
            return;
        }
        if visible_now
            && settled
            && read
            && ui.input(|i| {
                i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::Enter)
            })
        {
            self.resolve_approval(true);
            return;
        }

        let title = pending.prompt.title.clone();
        let detail = pending.detail();
        let scroll_id = pending.shown_at;

        self.draw_bar_header(ui, ctx, true);
        let y = ui.cursor().top();
        ui.painter().line_segment(
            [Pos2::new(16.0, y), Pos2::new(BAR_SHEET_W - 16.0, y)],
            Stroke::new(1.0_f32, LINE),
        );

        let mut decision: Option<bool> = None;
        let mut at_end = false;

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(&title)
                        .color(TEXT)
                        .font(font_semibold(17.5)),
                );
                ui.add_space(4.0);
                let page_down = ui.input(|i| {
                    i.key_pressed(egui::Key::PageDown) || i.key_pressed(egui::Key::ArrowDown)
                });
                let text = egui::ScrollArea::vertical()
                    .id_salt(scroll_id)
                    .max_height(approval_text_height(&detail))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if page_down {
                            ui.scroll_with_delta(vec2(0.0, -60.0));
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&detail)
                                    .color(TEXT_2)
                                    .font(font_regular(14.0)),
                            )
                            .wrap(),
                        );
                    });
                at_end = text.state.offset.y + text.inner_rect.height() >= text.content_size.y - 2.0;
                ui.add_space(14.0);

                // Side-by-side equal buttons
                let btn_w = (ui.available_width() - 10.0) * 0.5;
                ui.horizontal(|ui| {
                    if quiet_button(ui, t("Don’t do it", "Gör det inte"), vec2(btn_w, 38.0)).clicked() {
                        decision = Some(false);
                    }
                    ui.add_space(2.0);
                    let allow_label = if settled { t("Allow", "Tillåt") } else { t("Wait…", "Vänta…") };
                    if primary_button(ui, allow_label, vec2(btn_w, 38.0), settled && read).clicked() {
                        decision = Some(true);
                    }
                });

                ui.add_space(10.0);
                let what_to_do = match read {
                    false => t("Scroll to the end first.", "Bläddra till slutet först."),
                    true if said_yes => t("Your voice can’t allow it: click Allow.", "Rösten räcker inte: klicka på Tillåt."),
                    true => t("Click Allow to continue.", "Klicka på Tillåt för att fortsätta."),
                };
                ui.label(
                    egui::RichText::new(tf!(
                        "{what_to_do} Denies automatically in {:.0}s.", "{what_to_do} Blir ett nej om {:.0} s.", remaining.ceil()
                    ))
                    .color(if said_yes { WARN } else { TEXT_2 })
                    .font(font_regular(13.0)),
                );
            });

        if let Some(p) = self.pending_approval.as_mut() {
            if visible_now {
                p.read |= at_end;
            }
        }
        if let Some(allow) = decision {
            self.resolve_approval(allow);
        }
    }

    // ========================================================================
    // Settings Drill-Down
    // ========================================================================
    fn draw_subpage_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, title: &str) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR_H), Sense::hover());
        let drag_resp = ui.interact(
            Rect::from_min_max(
                Pos2::new(rect.left() + 40.0, rect.top()),
                Pos2::new(rect.right() - 44.0, rect.bottom()),
            ),
            ui.id().with("sub_drag"),
            Sense::drag(),
        );
        if drag_resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // Back `<` button
        let back_rect = Rect::from_center_size(
            Pos2::new(rect.left() + 24.0, rect.center().y),
            vec2(30.0, 30.0),
        );
        let mut back_ui = ui.new_child(egui::UiBuilder::new().max_rect(back_rect));
        if circle_button(
            &mut back_ui,
            30.0,
            Color32::TRANSPARENT,
            FILL,
            t("Back", "Tillbaka"),
            |p, c| {
                draw_chevron(p, c, false, TEXT);
            },
        )
        .clicked()
        {
            self.view = ActiveView::SettingsRoot;
        }

        ui.painter().text(
            Pos2::new(rect.left() + 48.0, rect.center().y),
            Align2::LEFT_CENTER,
            title,
            font_semibold(16.0),
            TEXT,
        );

        let close_rect = Rect::from_center_size(
            Pos2::new(rect.right() - 24.0, rect.center().y),
            vec2(30.0, 30.0),
        );
        let mut close_ui = ui.new_child(egui::UiBuilder::new().max_rect(close_rect));
        if circle_button(
            &mut close_ui,
            30.0,
            Color32::TRANSPARENT,
            FILL,
            t("Close", "Stäng"),
            |p, c| {
                draw_close_icon(p, c, 20.0, TEXT);
            },
        )
        .clicked()
        {
            self.leave_page();
        }

        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + 16.0, rect.bottom()),
                Pos2::new(rect.right() - 16.0, rect.bottom()),
            ],
            Stroke::new(1.0_f32, LINE),
        );
    }

    fn draw_settings_root(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_bar_header(ui, ctx, true);
        let y = ui.cursor().top();
        ui.painter().line_segment(
            [Pos2::new(16.0, y), Pos2::new(BAR_SHEET_W - 16.0, y)],
            Stroke::new(1.0_f32, LINE),
        );

        let key_sub = self.cfg.api_key_status();
        if settings_nav_row(ui, "Google Gemini", Some(&key_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.draft_key_input.clear();
            self.key_msg = None;
            self.view = ActiveView::SettingsKey;
        }

        let voice_sub = if self.cfg.gemini_live_reply_audio {
            tf!("Answers aloud · {}", "Svarar med röst · {}", self.cfg.gemini_live_voice)
        } else {
            t("Answers in text", "Svarar med text").to_string()
        };
        if settings_nav_row(ui, t("Voice", "Röst"), Some(&voice_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.mic_devices = audio_io::list_input_devices();
            self.view = ActiveView::SettingsVoice;
        }

        let ask_sub = if self.cfg.allow_all {
            t("Allow everything (checks off)", "Tillåt allt (kontroller av)")
        } else {
            match self.cfg.review {
                ReviewMode::Matters => t("Moving, sending, buying, deleting", "Flytta, skicka, köpa, ta bort"),
                ReviewMode::All => t("Every click and keystroke", "Varje klick och tangent"),
                ReviewMode::Never => t("Never asks", "Frågar aldrig"),
            }
        };
        if settings_nav_row(ui, t("Ask before", "Fråga först"), Some(ask_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.view = ActiveView::SettingsAskBefore;
        }

        let count = self.monitors.len().max(1);
        let scr_sub = if self.cfg.shows_all_screens() && count > 1 {
            t("Google sees all of them", "Google ser alla").to_string()
        } else if self.cfg.follow_screen && count > 1 {
            let number = self.selected_screen + 1;
            tf!("Automatic · now screen {number} of {count}", "Automatiskt · nu skärm {number} av {count}")
        } else {
            let number = self.chosen_screen() + 1;
            tf!("Screen {number} of {count}", "Skärm {number} av {count}")
        };
        if settings_nav_row(ui, t("Screen", "Skärm"), Some(&scr_sub), None).clicked() {
            self.view = ActiveView::SettingsScreen;
        }

        if settings_nav_row(ui, t("Shortcut", "Genväg"), Some(&self.cfg.hotkey), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.view = ActiveView::SettingsShortcut;
        }

        let mut login = self.cfg.open_at_login;
        if settings_toggle_row(ui, t("Open at login", "Öppna vid inloggning"), None, &mut login) {
            self.draft_cfg = self.cfg.clone();
            self.draft_cfg.open_at_login = login;
            self.save_config_now();
        }

        let ver = format!("Version {}", env!("CARGO_PKG_VERSION"));
        if settings_nav_row(ui, t("More", "Mer"), None, Some(&ver)).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.view = ActiveView::SettingsMore;
        }
    }

    /// Put the typed key in the draft. False, with the reason on screen, when it
    /// can't be kept, so nothing else is saved as if it had worked.
    fn keep_typed_key(&mut self) -> bool {
        if self.draft_key_input.trim().is_empty() {
            return true;
        }
        match self.draft_cfg.set_api_key(&self.draft_key_input) {
            Ok(()) => {
                self.draft_key_input.clear();
                true
            }
            Err(e) => {
                self.key_msg = Some(Err(e));
                false
            }
        }
    }

    /// Save the typed key and start using Google. False when there is no key to use.
    fn use_key(&mut self) -> bool {
        if !self.keep_typed_key() {
            return false;
        }
        let chosen = AppConfig { must_choose: false, ..self.draft_cfg.clone() };
        if let Err(why) = chosen.ready_key() {
            self.key_msg = Some(Err(why));
            return false;
        }
        self.draft_cfg.must_choose = false;
        self.draft_cfg.setup_done = true;
        if self.monitors.len() > 1 {
            // They have just read it, see `what_google_gets`.
            self.draft_cfg.all_screens.get_or_insert(true);
        }
        self.save_config_now();
        true
    }

    /// The field for the key, where to get one and what happened to it.
    fn draw_key_field(&mut self, ui: &mut egui::Ui) {
        let saved = self.draft_cfg.api_key().is_some();
        egui::Frame::new()
            .fill(WELL)
            .corner_radius(CornerRadius::same(RADIUS_TILE))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft_key_input)
                        .frame(false)
                        .password(true)
                        .font(font_mono(14.0))
                        .hint_text(if saved {
                            t("Saved. Paste to replace it", "Sparad. Klistra in för att byta")
                        } else {
                            t("Paste your key from Google", "Klistra in din nyckel från Google")
                        })
                        .desired_width(f32::INFINITY),
                );
            });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(t(
                "Encrypted by Windows and only ever sent to Google.",
                "Krypteras av Windows och skickas bara till Google.",
            ))
            .color(OK)
            .font(font_regular(13.0)),
        );
        ui.add_space(6.0);
        let (url, name) = KEY_PAGE;
        if link_button(ui, &tf!("Get a key at {name}", "Hämta en nyckel hos {name}"), url).clicked() {
            if let Err(e) = glide_core::system::open_https_url(url) {
                self.key_msg = Some(Err(e.to_string()));
            }
        }
        if let Some(msg) = &self.key_msg {
            ui.add_space(8.0);
            let (text, color) = match msg {
                Ok(text) => (text, OK),
                Err(text) => (text, STOP),
            };
            ui.add(egui::Label::new(egui::RichText::new(text).color(color).font(font_regular(13.5))).wrap());
        }
    }

    /// Ask Google about the typed key, or the saved one.
    fn test_key(&mut self) {
        let mut cfg = self.draft_cfg.clone();
        let typed = self.draft_key_input.trim();
        if let Err(e) = if typed.is_empty() { Ok(()) } else { cfg.set_api_key(typed) } {
            self.key_msg = Some(Err(e));
            return;
        }
        self.key_msg = Some(Ok(t("Testing the key…", "Testar nyckeln…").to_string()));
        let _ = self.runtime.cmd_tx.send(AppCommand::CheckKey(cfg));
    }

    fn draw_settings_key(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, "Google Gemini");
        egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 14)).show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(self.what_google_gets()).color(TEXT_2).font(font_regular(13.5)),
                )
                .wrap(),
            );
            ui.add_space(14.0);
            ui.label(
                egui::RichText::new(t("API key", "API-nyckel")).color(TEXT_2).font(font_regular(13.0)),
            );
            ui.add_space(4.0);
            self.draw_key_field(ui);
        });
        let bottom = Rect::from_min_max(
            Pos2::new(ui.max_rect().left() + 16.0, ui.max_rect().bottom() - 50.0),
            Pos2::new(ui.max_rect().right() - 16.0, ui.max_rect().bottom() - 14.0),
        );
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(bottom));
        row.horizontal(|ui| {
            if quiet_button(ui, t("Test", "Testa"), vec2(90.0, 36.0)).clicked() {
                self.test_key();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if primary_button(ui, t("Save", "Spara"), vec2(110.0, 36.0), true).clicked() && self.use_key() {
                    self.view = ActiveView::SettingsRoot;
                }
            });
        });
    }

    fn draw_settings_voice(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("Voice", "Röst"));

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let lang_idx = match self.draft_cfg.language {
                    Language::Auto => 0,
                    Language::Sv => 1,
                    Language::En => 2,
                };
                if let Some(pick) =
                    segmented_row(ui, t("Language", "Språk"), &["Auto", "Svenska", "English"], lang_idx)
                {
                    self.draft_cfg.language = match pick {
                        1 => Language::Sv,
                        2 => Language::En,
                        _ => Language::Auto,
                    };
                    self.save_config_now();
                }

                let reply_idx = if self.draft_cfg.gemini_live_reply_audio { 0 } else { 1 };
                if let Some(pick) = segmented_row(
                    ui,
                    t("Reply mode", "Svarar med"),
                    &[t("Voice & text", "Röst och text"), t("Text only", "Bara text")],
                    reply_idx,
                ) {
                    self.draft_cfg.gemini_live_reply_audio = pick == 0;
                    self.save_config_now();
                }

                let mut act_early = self.draft_cfg.act_while_speaking;
                if settings_toggle_row(
                    ui,
                    t("Act while speaking", "Agera medan du pratar"),
                    Some(t("Open an app, scroll or click a link before you finish the sentence", "Öppna program, scrolla och klicka på länkar innan du har pratat klart")),
                    &mut act_early,
                ) {
                    self.draft_cfg.act_while_speaking = act_early;
                    self.save_config_now();
                }

                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(t("Gemini’s voice", "Geminis röst"))
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                        ui.add_space(6.0);
                        egui::ComboBox::from_id_salt("gemini_live_voice_combo")
                            .selected_text(&self.draft_cfg.gemini_live_voice)
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for v in GEMINI_LIVE_VOICES {
                                    let voice = &mut self.draft_cfg.gemini_live_voice;
                                    if ui.selectable_value(voice, v.to_string(), v).changed() {
                                        self.save_config_now();
                                    }
                                }
                            });
                    });

                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(t("Microphone", "Mikrofon"))
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                        ui.add_space(6.0);
                        let cur_mic = if self.draft_cfg.mic_device.is_empty() {
                            t("System default", "Windows standard")
                        } else {
                            &self.draft_cfg.mic_device
                        };
                        egui::ComboBox::from_id_salt("voice_mic_combo")
                            .selected_text(cur_mic)
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_value(
                                        &mut self.draft_cfg.mic_device,
                                        String::new(),
                                        t("System default", "Windows standard"),
                                    )
                                    .changed()
                                {
                                    self.save_config_now();
                                }
                                let list = self.mic_devices.clone();
                                for dev in list {
                                    if ui
                                        .selectable_value(
                                            &mut self.draft_cfg.mic_device,
                                            dev.clone(),
                                            &dev,
                                        )
                                        .changed()
                                    {
                                        self.save_config_now();
                                    }
                                }
                            });
                        ui.add_space(8.0);
                        let label = t("Test the microphone", "Testa mikrofonen");
                        if quiet_button(ui, label, vec2(150.0, 32.0)).clicked() {
                            self.open_mic_test();
                        }
                    });
            });
    }

    fn draw_settings_ask_before(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("Ask before", "Fråga först"));
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                if radio_choice_row(
                    ui,
                    self.draft_cfg.review == ReviewMode::Matters,
                    t("Only when it matters", "Bara när det spelar roll"),
                    t("Moving, sending, buying, deleting", "Flytta, skicka, köpa, ta bort"),
                    Some(t("Suggested", "Förslag")),
                )
                .clicked()
                {
                    self.draft_cfg.review = ReviewMode::Matters;
                    self.save_config_now();
                }
                if radio_choice_row(
                    ui,
                    self.draft_cfg.review == ReviewMode::All,
                    t("Every click and keystroke", "Varje klick och tangent"),
                    t("Asks before clicks, typing and most shortcuts", "Frågar före klick, text och de flesta genvägar"),
                    None,
                )
                .clicked()
                {
                    self.draft_cfg.review = ReviewMode::All;
                    self.save_config_now();
                }
                if radio_choice_row(
                    ui,
                    self.draft_cfg.review == ReviewMode::Never,
                    t("Never", "Aldrig"),
                    t("Numbers and sensitive workflows still ask", "Nummer och känsliga arbetsflöden frågar ändå"),
                    None,
                )
                .clicked()
                {
                    self.draft_cfg.review = ReviewMode::Never;
                    self.save_config_now();
                }

                ui.add_space(6.0);
                let y = ui.cursor().top();
                ui.painter().line_segment(
                    [Pos2::new(16.0, y), Pos2::new(BAR_SHEET_W - 16.0, y)],
                    Stroke::new(1.0_f32, LINE),
                );
                ui.add_space(6.0);

                let mut allow_all = self.draft_cfg.allow_all;
                if settings_toggle_row(
                    ui,
                    t("Allow everything", "Tillåt allt"),
                    Some(t("Turns off questions, checks and blocks", "Stänger av frågor, kontroller och spärrar")),
                    &mut allow_all,
                ) {
                    self.draft_cfg.allow_all = allow_all;
                    self.save_config_now();
                }
                if self.draft_cfg.allow_all {
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(12, 4))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(
                                        t("All safety checks are off on this PC. Press Stop or Esc at any time to interrupt.", "Alla säkerhetskontroller är av på den här datorn. Tryck på Stopp eller Esc när som helst för att avbryta."),
                                    )
                                    .color(WARN)
                                    .font(font_regular(13.0)),
                                )
                                .wrap(),
                            );
                        });
                }
            });
    }

    /// The one chosen in Settings, or the last one while that is unplugged.
    fn chosen_screen(&self) -> usize {
        self.cfg.screen_index.min(self.monitors.len().saturating_sub(1))
    }

    fn draw_settings_screen(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("Screen", "Skärm"));
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                let mons = self.monitors.clone();
                let (follows, all) = (self.cfg.follow_screen, self.cfg.shows_all_screens() && self.monitors.len() > 1);
                let mut choice = None;
                let suggested = Some(t("Suggested", "Förslag"));
                if mons.len() > 1 {
                    let sub = t("Google sees them all. Costs more", "Google ser alla. Kostar mer");
                    if radio_choice_row(ui, all, t("All screens", "Alla skärmar"), sub, suggested).clicked() {
                        choice = Some(ToShow::All);
                    }
                }
                let sub = t("The one with the window you use", "Den med fönstret du använder");
                if radio_choice_row(ui, follows && !all, t("Automatic", "Automatiskt"), sub, suggested.filter(|_| mons.len() < 2)).clicked() {
                    choice = Some(ToShow::InUse);
                }
                for (i, m) in mons.iter().enumerate() {
                    let title = if m.primary {
                        tf!("Screen {} (Main)", "Skärm {} (huvudskärm)", i + 1)
                    } else {
                        tf!("Screen {}", "Skärm {}", i + 1)
                    };
                    let sub = format!("{} × {}", m.width, m.height);
                    if radio_choice_row(ui, !follows && self.chosen_screen() == i, &title, &sub, None).clicked() {
                        choice = Some(ToShow::One(i));
                    }
                }
                if let Some(choice) = choice {
                    if let ToShow::One(index) = choice {
                        self.selected_screen = index;
                    }
                    self.shows_the_ai(choice);
                }
            });
    }

    fn draw_settings_shortcut(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("Shortcut", "Genväg"));
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                for hk in HOTKEY_CHOICES {
                    let chosen = self.draft_cfg.hotkey == hk;
                    let sub = match chosen && self.hotkey_mgr.is_some() && self.active_hotkey.is_none() {
                        true => t("Doesn’t work: another program uses it", "Fungerar inte: ett annat program använder den"),
                        false => t("Tap to show or hide, hold to talk", "Tryck: visa eller dölj. Håll: prata"),
                    };
                    if radio_choice_row(
                        ui,
                        chosen,
                        hk,
                        sub,
                        if hk == "Ctrl+Space" {
                            Some(t("Suggested", "Förslag"))
                        } else {
                            None
                        },
                    )
                    .clicked()
                    {
                        self.draft_cfg.hotkey = hk.to_string();
                        self.save_config_now();
                    }
                }
            });
    }

    fn draw_settings_more(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("More", "Mer"));

        let spd_idx = match self.draft_cfg.cursor_speed {
            CursorSpeed::Slow => 0,
            CursorSpeed::Normal => 1,
            CursorSpeed::Fast => 2,
            CursorSpeed::Instant => 3,
        };
        if let Some(pick) = segmented_row(
            ui,
            t("AI pointer", "AI-pekare"),
            &[t("Slow", "Långsam"), t("Normal", "Normal"), t("Fast", "Snabb"), t("Instant", "Direkt")],
            spd_idx,
        ) {
            self.draft_cfg.cursor_speed = match pick {
                0 => CursorSpeed::Slow,
                1 => CursorSpeed::Normal,
                2 => CursorSpeed::Fast,
                _ => CursorSpeed::Instant,
            };
            self.save_config_now();
        }

        let theme_idx = match self.draft_cfg.overlay_style {
            OverlayStyle::Fairway => 0,
            OverlayStyle::Ocean => 1,
            OverlayStyle::HighContrast => 2,
            OverlayStyle::Amber => 3,
        };
        if let Some(pick) = segmented_row(
            ui,
            t("Colors", "Färger"),
            &[t("Fairway", "Farled"), t("Ocean", "Hav"), t("Contrast", "Kontrast"), t("Amber", "Bärnsten")],
            theme_idx,
        ) {
            self.draft_cfg.overlay_style = match pick {
                0 => OverlayStyle::Fairway,
                1 => OverlayStyle::Ocean,
                2 => OverlayStyle::HighContrast,
                _ => OverlayStyle::Amber,
            };
            self.save_config_now();
        }

        if settings_nav_row(
            ui,
            t("Show numbered controls", "Visa nummer på knappar"),
            Some(t("In the window you use (“show numbers”)", "I fönstret du använder (”visa nummer”)")),
            None,
        )
        .clicked()
        {
            let _ = self.runtime.cmd_tx.send(AppCommand::ToggleNumbers);
            self.view = ActiveView::Bar;
        }

        if settings_nav_row(
            ui,
            t("Check my computer", "Kolla min dator"),
            Some(t("Screens, encryption, buttons and speech", "Skärmar, kryptering, knappar och tal")),
            None,
        )
        .clicked()
        {
            let _ = self.runtime.cmd_tx.send(AppCommand::RunSelfCheck);
        }

        if settings_nav_row(ui, t("Set up again", "Gör om inställningen"), None, None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.draft_key_input.clear();
            self.view = ActiveView::SetupWelcome;
        }

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(t("Instructions", "Instruktioner"))
                        .color(TEXT_2)
                        .font(font_regular(13.0)),
                );
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(WELL)
                    .corner_radius(CornerRadius::same(RADIUS_TILE))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        // Room for four lines. The rest can be scrolled to.
                        let resp = egui::ScrollArea::vertical().max_height(74.0).show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.draft_cfg.instructions)
                                    .frame(false)
                                    .desired_rows(2)
                                    .hint_text(t("How Glide should work with you...", "Hur Glide ska arbeta med dig..."))
                                    .desired_width(f32::INFINITY),
                            )
                        });
                        if resp.inner.lost_focus() {
                            self.keep_instructions();
                        }
                    });
            });
    }

    // ========================================================================
    // Sea-Chart Welcome & Setup
    // ========================================================================
    fn draw_setup_chrome(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> Rect {
        let full = ui.max_rect();
        draw_sea_chart_bg(ui.painter(), full);

        // Top drag strip + square × close top-right
        let drag_resp = ui.interact(
            Rect::from_min_size(full.min, vec2(full.width() - 48.0, 44.0)),
            ui.id().with("setup_drag"),
            Sense::drag(),
        );
        if drag_resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        let close_rect = Rect::from_center_size(
            Pos2::new(full.right() - 24.0, full.top() + 24.0),
            vec2(30.0, 30.0),
        );
        let mut close_ui = ui.new_child(egui::UiBuilder::new().max_rect(close_rect));
        if circle_button(
            &mut close_ui,
            30.0,
            Color32::TRANSPARENT,
            FILL,
            t("Skip to bar", "Hoppa över"),
            |p, c| {
                draw_close_icon(p, c, 20.0, TEXT);
            },
        )
        .clicked()
        {
            self.cfg.setup_done = true;
            self.leave_mic_test(ActiveView::Bar);
            let _ = self
                .runtime
                .cmd_tx
                .send(AppCommand::UpdateConfig(self.cfg.clone()));
            self.view = ActiveView::Bar;
        }
        full
    }

    fn draw_setup_welcome(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = self.draw_setup_chrome(ui, ctx);
        let time = ui.input(|i| i.time);

        // Preview floating bar in center of chart
        let preview = Rect::from_center_size(
            Pos2::new(full.center().x, full.top() + 148.0),
            vec2(348.0, 48.0),
        );
        ui.painter()
            .rect_filled(preview, CornerRadius::same(8), SURFACE_TOP);
        ui.painter().rect_stroke(
            preview,
            CornerRadius::same(8),
            Stroke::new(1.0_f32, LINE),
            egui::StrokeKind::Inside,
        );
        draw_sail_logo(
            ui.painter(),
            Rect::from_center_size(
                Pos2::new(preview.left() + 26.0, preview.center().y),
                vec2(24.0, 24.0),
            ),
        );
        ui.painter().text(
            Pos2::new(preview.left() + 50.0, preview.center().y),
            Align2::LEFT_CENTER,
            t("Put my screenshots in a folder", "Lägg mina skärmbilder i en mapp"),
            font_regular(14.5),
            TEXT,
        );
        draw_beacon_spinner(
            ui.painter(),
            Pos2::new(preview.right() - 56.0, preview.center().y),
            10.5,
            time,
        );
        let stop_sq = Rect::from_center_size(
            Pos2::new(preview.right() - 22.0, preview.center().y),
            vec2(30.0, 30.0),
        );
        ui.painter()
            .rect_filled(stop_sq, CornerRadius::same(RADIUS_CONTROL), PORT);
        ui.painter().rect_filled(
            Rect::from_center_size(stop_sq.center(), vec2(8.0, 8.0)),
            CornerRadius::same(1),
            TEXT,
        );

        // Display heading bottom-left
        let tx = full.left() + 52.0;
        ui.painter().text(
            Pos2::new(tx, full.bottom() - 168.0),
            Align2::LEFT_TOP,
            t("Your computer,\nby voice", "Din dator,\nmed rösten"),
            font_semibold(34.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.bottom() - 78.0),
            Align2::LEFT_TOP,
            t("Say what you want, or type it. Glide sees your screen\nand does the clicking.", "Säg vad du vill, eller skriv det. Glide ser din skärm\noch gör klicken."),
            font_regular(15.0),
            TEXT_2,
        );

        // Signal-yellow main button bottom-right (Rule 1)
        let btn_rect = Rect::from_min_size(
            Pos2::new(full.right() - 156.0, full.bottom() - 62.0),
            vec2(124.0, 40.0),
        );
        let mut btn_ui = ui.new_child(egui::UiBuilder::new().max_rect(btn_rect));
        if primary_button(&mut btn_ui, t("Set up Glide", "Kom igång"), vec2(124.0, 40.0), true).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.key_msg = None;
            self.view = ActiveView::SetupKey;
        }
    }

    fn draw_setup_key(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = self.draw_setup_chrome(ui, ctx);
        let (title, text) = if self.cfg.must_choose {
            (
                t("Glide now uses Google", "Glide använder Google nu"),
                t("The other AIs are gone. Your other settings are still here.", "De andra AI:erna är borta. Dina andra inställningar är kvar."),
            )
        } else {
            (
                t("Connect to Google", "Anslut till Google"),
                t("Glide uses Gemini Live, and you need a key of your own.", "Glide använder Gemini Live, och du behöver en egen nyckel."),
            )
        };
        self.draw_setup_title(ui, full, title, text);
        let mut card = self.setup_card(ui, full);
        card.add(
            egui::Label::new(egui::RichText::new(self.what_google_gets()).color(TEXT_2).font(font_regular(13.5))).wrap(),
        );
        card.add_space(12.0);
        self.draw_key_field(&mut card);

        let (back, next) = self.setup_buttons(ui, full, t("Continue", "Fortsätt"));
        let test = Rect::from_min_size(Pos2::new(full.left() + 92.0, full.bottom() - 56.0), vec2(90.0, 34.0));
        let mut test_ui = ui.new_child(egui::UiBuilder::new().max_rect(test));
        if quiet_button(&mut test_ui, t("Test", "Testa"), vec2(90.0, 34.0)).clicked() {
            self.test_key();
        } else if back {
            self.view = ActiveView::SetupWelcome;
        } else if next && self.use_key() {
            self.open_mic_test();
        }
    }

    fn open_mic_test(&mut self) {
        // One microphone, one use at a time.
        if self.mic_active {
            let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
        }
        self.draft_cfg = self.cfg.clone();
        self.mic_devices = audio_io::list_input_devices();
        self.mic_test = MicTest::Off;
        self.view = ActiveView::SetupMic;
    }

    fn leave_mic_test(&mut self, view: ActiveView) {
        if matches!(self.mic_test, MicTest::Listening(_)) {
            let _ = self.runtime.cmd_tx.send(AppCommand::TestMic(false));
        }
        self.mic_test = MicTest::Off;
        self.view = view;
    }

    fn draw_setup_title(&self, ui: &egui::Ui, full: Rect, title: &str, text: &str) {
        let tx = full.left() + 48.0;
        ui.painter().text(
            Pos2::new(tx, full.top() + 36.0),
            Align2::LEFT_TOP,
            title,
            font_semibold(30.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.top() + 78.0),
            Align2::LEFT_TOP,
            text,
            font_regular(14.5),
            TEXT_2,
        );
    }

    /// The dark card in the middle of a setup page, with room for its contents.
    fn setup_card(&self, ui: &mut egui::Ui, full: Rect) -> egui::Ui {
        let card = Rect::from_min_size(
            Pos2::new(full.left() + 48.0, full.top() + 116.0),
            vec2(full.width() - 96.0, 234.0),
        );
        ui.painter()
            .rect_filled(card, CornerRadius::same(RADIUS_CARD), SURFACE_TOP);
        ui.painter().rect_stroke(
            card,
            CornerRadius::same(RADIUS_CARD),
            Stroke::new(1.0_f32, LINE),
            egui::StrokeKind::Inside,
        );
        ui.new_child(egui::UiBuilder::new().max_rect(card.shrink2(vec2(18.0, 16.0))))
    }

    /// Back at the left and the yellow button at the right. Returns (back, next).
    fn setup_buttons(&self, ui: &mut egui::Ui, full: Rect, next: &str) -> (bool, bool) {
        let back = Rect::from_min_size(
            Pos2::new(full.left() + 48.0, full.bottom() - 56.0),
            vec2(34.0, 34.0),
        );
        let mut back_ui = ui.new_child(egui::UiBuilder::new().max_rect(back));
        let back = quiet_button(&mut back_ui, "<", vec2(34.0, 34.0)).clicked();
        let next_rect = Rect::from_min_size(
            Pos2::new(full.right() - 168.0, full.bottom() - 60.0),
            vec2(120.0, 40.0),
        );
        let mut next_ui = ui.new_child(egui::UiBuilder::new().max_rect(next_rect));
        (back, primary_button(&mut next_ui, next, vec2(120.0, 40.0), true).clicked())
    }

    fn draw_setup_mic(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = self.draw_setup_chrome(ui, ctx);
        self.draw_setup_title(
            ui,
            full,
            t("Try your microphone", "Prova din mikrofon"),
            t(
                "Say something and see what Glide hears. It stays on this PC.",
                "Säg något och se vad Glide hör. Det stannar på datorn.",
            ),
        );
        let time = ui.input(|i| i.time);
        let mut card = self.setup_card(ui, full);

        let swell = Rect::from_min_size(card.min_rect().min, vec2(card.available_width(), 46.0));
        let listening = matches!(self.mic_test, MicTest::Listening(_));
        let level = f32::from_bits(self.runtime.audio_level.load(Ordering::Relaxed));
        draw_sea_swell(card.painter(), swell, time, if listening { level } else { 0.0 }, listening);
        card.add_space(58.0);

        card.horizontal(|ui| {
            let label = match self.mic_test {
                MicTest::Off => t("Start", "Börja"),
                MicTest::Listening(_) => t("Stop", "Stopp"),
                MicTest::Working => t("One moment…", "Ett ögonblick…"),
                MicTest::Done(_) => t("Try again", "Försök igen"),
            };
            if quiet_button(ui, label, vec2(120.0, 34.0)).clicked() {
                match self.mic_test {
                    MicTest::Working => {}
                    MicTest::Listening(_) => {
                        let _ = self.runtime.cmd_tx.send(AppCommand::TestMic(false));
                        self.mic_test = MicTest::Off;
                    }
                    _ => {
                        let _ = self.runtime.cmd_tx.send(AppCommand::TestMic(true));
                        self.mic_test = MicTest::Listening(Instant::now());
                    }
                }
            }
            ui.add_space(12.0);
            let shown = if self.draft_cfg.mic_device.is_empty() {
                t("System default", "Windows standard")
            } else {
                &self.draft_cfg.mic_device
            };
            let mut picked = None;
            egui::ComboBox::from_id_salt("setup_mic")
                .selected_text(shown)
                .width(ui.available_width())
                .truncate()
                .show_ui(ui, |ui| {
                    let current = &self.draft_cfg.mic_device;
                    let standard = t("System default", "Windows standard");
                    if ui.selectable_label(current.is_empty(), standard).clicked() {
                        picked = Some(String::new());
                    }
                    for device in &self.mic_devices {
                        if ui.selectable_label(current == device, device).clicked() {
                            picked = Some(device.clone());
                        }
                    }
                });
            if let Some(device) = picked {
                if listening {
                    let _ = self.runtime.cmd_tx.send(AppCommand::TestMic(false));
                }
                self.mic_test = MicTest::Off;
                self.draft_cfg.mic_device = device;
                self.save_config_now();
            }
        });
        card.add_space(14.0);

        let quiet = matches!(self.mic_test, MicTest::Listening(since) if since.elapsed().as_secs() >= 8);
        let (text, color, trouble) = match &self.mic_test {
            MicTest::Off => (String::new(), TEXT_2, false),
            MicTest::Listening(_) if quiet => (
                t(
                    "Glide hears nothing yet. Try another microphone, or check that Windows lets apps use it.",
                    "Glide hör inget än. Prova en annan mikrofon, eller se om Windows låter program använda den.",
                )
                .to_string(),
                WARN,
                true,
            ),
            MicTest::Listening(_) => (
                t("Listening. Say a whole sentence.", "Lyssnar. Säg en hel mening.").to_string(),
                TEXT_2,
                false,
            ),
            MicTest::Working => (
                t("Turning it into text…", "Gör det till text…").to_string(),
                TEXT_2,
                false,
            ),
            MicTest::Done(Ok(words)) if words.trim().is_empty() => (
                t(
                    "There was sound, but no words. Speak a little louder or closer.",
                    "Det kom ljud, men inga ord. Prata lite högre eller närmare.",
                )
                .to_string(),
                WARN,
                false,
            ),
            MicTest::Done(Ok(words)) => {
                let words = glide_core::approval::visible(words.trim());
                (tf!("Glide heard: “{words}”", "Glide hörde: ”{words}”"), OK, false)
            }
            MicTest::Done(Err(e)) => (e.clone(), STOP, true),
        };
        card.add(egui::Label::new(egui::RichText::new(text).color(color).font(font_regular(14.5))).wrap());
        if trouble {
            card.add_space(8.0);
            let label = t("Open Windows’ microphone settings", "Öppna Windows mikrofoninställningar");
            if quiet_button(&mut card, label, vec2(150.0, 32.0)).clicked() {
                if let Err(e) = glide_core::system::open_microphone_settings() {
                    self.mic_test = MicTest::Done(Err(e.to_string()));
                }
            }
        }

        let (back, next) = self.setup_buttons(ui, full, t("Next", "Nästa"));
        if back {
            self.leave_mic_test(ActiveView::SetupKey);
        } else if next {
            self.tried = [Tried::No, Tried::No];
            self.reply_text.clear();
            self.error_text = None;
            self.leave_mic_test(ActiveView::SetupTry);
        }
    }

    fn draw_setup_try(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = self.draw_setup_chrome(ui, ctx);
        self.draw_setup_title(
            ui,
            full,
            t("Two things to try", "Två saker att prova"),
            &tf!(
                "Press the button, or hold {} and say them.",
                "Tryck på knappen, eller håll ner {} och säg dem.",
                self.cfg.hotkey
            ),
        );
        let mut card = self.setup_card(ui, full);
        let about = [
            t("Works with any app you have installed.", "Fungerar med alla program du har."),
            t(
                "Puts a number on each button in that window. Then say “click 3”.",
                "Sätter ett nummer på varje knapp i fönstret. Säg sedan ”klicka 3”.",
            ),
        ];
        let running = self.tried.contains(&Tried::Running);
        for (i, what) in things_to_try().into_iter().enumerate() {
            card.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() - 130.0);
                    ui.label(egui::RichText::new(tf!("“{what}”", "”{what}”")).color(TEXT).font(font_semibold(16.0)));
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(egui::RichText::new(about[i]).color(TEXT_2).font(font_regular(13.0))).wrap(),
                    );
                    ui.add_space(2.0);
                    let (text, color) = match &self.tried[i] {
                        Tried::No => (String::new(), TEXT_3),
                        Tried::Running => (t("Doing it…", "Gör det…").to_string(), BEACON),
                        Tried::Worked => (t("It worked", "Det fungerade").to_string(), OK),
                        Tried::Failed(e) => (e.clone(), STOP),
                    };
                    ui.add(egui::Label::new(egui::RichText::new(text).color(color).font(font_regular(13.0))).wrap());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    if quiet_button(ui, t("Try it", "Prova"), vec2(104.0, 34.0)).clicked() && !running {
                        self.tried[i] = Tried::Running;
                        self.send_request(AppCommand::SendPrompt(what.to_string()));
                    }
                });
            });
            card.add_space(12.0);
        }
        // What someone said themselves shows up here.
        let own = !running && self.tried.iter().all(|t| !matches!(t, Tried::Worked | Tried::Failed(_)));
        let said = if self.mic_active || self.wave_mode != WaveMode::Idle {
            Some((self.status_text.clone(), BEACON))
        } else if own {
            self.error_text.clone().map(|e| (e, STOP)).or_else(|| {
                let reply = self.reply_text.trim();
                (!reply.is_empty()).then(|| (reply.to_string(), OK))
            })
        } else {
            None
        };
        if let Some((text, color)) = said {
            text_line(
                ui.painter(),
                Pos2::new(full.left() + 100.0, full.bottom() - 39.0),
                Align2::LEFT_CENTER,
                &text,
                font_regular(13.5),
                color,
                full.width() - 100.0 - 184.0,
            );
        }

        let (back, done) = self.setup_buttons(ui, full, t("Done", "Klar"));
        if back {
            self.open_mic_test();
        } else if done {
            self.reply_text.clear();
            self.error_text = None;
            self.view = ActiveView::Bar;
        }
    }
}

impl eframe::App for GlideApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Remember it before Glide comes in front of it.
        window_in_use(&Default::default(), &self.runtime.last_target_hwnd);
        // Nobody sees what they write in a hidden window.
        if !self.visible && glide_core::system::active_window() == self.own_hwnd {
            self.give_keyboard_back();
        }
        self.drain_events();
        self.poll_system_events(ctx);
        self.tells_about_all_screens();
        self.sync_window_geometry(ctx);

        if self.view != ActiveView::Approval && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            let _ = self.runtime.cmd_tx.send(AppCommand::ClearDrawing);
            if self.is_busy() || self.mic_active || self.numbers_count > 0 {
                self.stop();
                self.mic_test = MicTest::Off;
            } else if !matches!(
                self.view,
                ActiveView::Bar
                    | ActiveView::SetupWelcome
                    | ActiveView::SetupKey
                    | ActiveView::SetupMic
                    | ActiveView::SetupTry
            ) {
                self.leave_page();
            }
        }
        if self.view != ActiveView::SettingsMore {
            self.keep_instructions();
        }
        if self.switches_mic(ctx) {
            let _ = self.runtime.cmd_tx.send(AppCommand::ToggleMic);
        }

        let moves = self.wave_mode != WaveMode::Idle
            || matches!(self.view, ActiveView::Approval | ActiveView::SetupWelcome | ActiveView::SetupMic);
        ctx.request_repaint_after(match (self.visible, moves) {
            (false, _) => CONCEALED_FRAME,
            (true, true) => Duration::from_millis(33),
            (true, false) => Duration::from_millis(120),
        });

        let outer = egui::Frame::new()
            .fill(SURFACE_TOP)
            .inner_margin(egui::Margin::ZERO);

        egui::CentralPanel::default().frame(outer).show(ctx, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            match self.view {
                ActiveView::Bar => self.draw_bar_header(ui, ctx, false),
                ActiveView::Reply => self.draw_reply_sheet(ui, ctx),
                ActiveView::Approval => self.draw_approval_sheet(ui, ctx),
                ActiveView::SettingsRoot => self.draw_settings_root(ui, ctx),
                ActiveView::SettingsKey => self.draw_settings_key(ui, ctx),
                ActiveView::SettingsVoice => self.draw_settings_voice(ui, ctx),
                ActiveView::SettingsAskBefore => self.draw_settings_ask_before(ui, ctx),
                ActiveView::SettingsScreen => self.draw_settings_screen(ui, ctx),
                ActiveView::SettingsShortcut => self.draw_settings_shortcut(ui, ctx),
                ActiveView::SettingsMore => self.draw_settings_more(ui, ctx),
                ActiveView::SetupWelcome => self.draw_setup_welcome(ui, ctx),
                ActiveView::SetupKey => self.draw_setup_key(ui, ctx),
                ActiveView::SetupMic => self.draw_setup_mic(ui, ctx),
                ActiveView::SetupTry => self.draw_setup_try(ui, ctx),
            }
        });

        // Glide waits with its own keys and clicks while someone writes here. The window
        // takes a moment to come in front.
        let clicked = |lately: Duration| self.field_clicked.is_some_and(|at| at.elapsed() < lately);
        let writing = clicked(Duration::from_millis(300))
            || (self.own_hwnd != 0 && glide_core::system::active_window() == self.own_hwnd)
                && ctx.wants_keyboard_input()
                && (!self.prompt_input.is_empty() || clicked(Duration::from_secs(5)));
        self.runtime.person.writing.store(writing && self.visible, Ordering::SeqCst);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.keep_instructions();
        let _ = self.runtime.cmd_tx.send(AppCommand::Shutdown);
        self.runtime.join_shutdown();
    }
}

/// What is told when another program has the shortcut.
fn shortcut_is_taken(hotkey: &str) -> String {
    tf!(
        "{hotkey} doesn’t work, since another program uses it. Choose another one in Settings → Shortcut.",
        "{hotkey} fungerar inte, för ett annat program använder den. Välj en annan i Inställningar → Genväg."
    )
}

/// The nearest place where all of the window is on one screen, and not behind the taskbar.
/// Everything but the screens is in points, `scale` pixels each.
fn on_the_screen(window: Rect, scale: f32, monitors: &[MonitorRect]) -> Pos2 {
    let room = |m: &MonitorRect| {
        Rect::from_min_size(
            Pos2::new(m.work_x as f32, m.work_y as f32) / scale,
            vec2(m.work_width as f32, m.work_height as f32) / scale,
        )
    };
    let fit = |room: Rect| {
        let along = |at: f32, long: f32, from: f32, to: f32| at.min(to - long).max(from);
        Pos2::new(
            along(window.left(), window.width(), room.left(), room.right()),
            along(window.top(), window.height(), room.top(), room.bottom()),
        )
    };
    let far = |place: &Pos2| place.distance(window.min);
    monitors.iter().map(|m| fit(room(m))).min_by(|a, b| far(a).total_cmp(&far(b))).unwrap_or(window.min)
}

/// The page to show with `--preview=<name>`.
fn preview_view(name: &str) -> Option<ActiveView> {
    Some(match name {
        "working" | "drawing" | "listening" | "reason" => ActiveView::Bar,
        "unfinished" => ActiveView::Reply,
        "question" => ActiveView::Approval,
        "settings" => ActiveView::SettingsRoot,
        "google" => ActiveView::SettingsKey,
        "voice" => ActiveView::SettingsVoice,
        "ask" => ActiveView::SettingsAskBefore,
        "screen" => ActiveView::SettingsScreen,
        "shortcut" => ActiveView::SettingsShortcut,
        "more" => ActiveView::SettingsMore,
        "welcome" => ActiveView::SetupWelcome,
        "key" => ActiveView::SetupKey,
        "mic" => ActiveView::SetupMic,
        "try" => ActiveView::SetupTry,
        _ => return None,
    })
}

impl GlideApp {
    /// Made-up contents for a preview.
    fn fill_preview(&mut self, name: &str) {
        match name {
            "working" => {
                self.status_text = tf!("Clicking “{}” · 2 of 4", "Klickar på ”{}” · 2 av 4", "Save the document");
                self.wave_mode = WaveMode::Acting;
            }
            "listening" | "reason" => {
                self.mic_active = true;
                self.wave_mode = WaveMode::Listening;
                self.status_text = match name {
                    "listening" => executor::listening(),
                    _ => t(
                        "Didn’t click “Send” yet: nothing there has those words",
                        "Klickade inte på ”Skicka”: det syns inte där",
                    ),
                }
                .to_string();
            }
            "drawing" => {
                let words = t("Turn on dark mode here", "Slå på mörkt läge här");
                let _ = self.runtime.cmd_tx.send(AppCommand::SendPrompt(format!("label {words}")));
            }
            "unfinished" => {
                self.error_text = Some(
                    t("Paused — you took over mouse or keyboard.", "Pausad. Du tog över musen eller tangentbordet.").into(),
                );
                self.unfinished = Some((String::new(), true));
            }
            "question" => {
                let items = ["Hej Sam! ".repeat(24), t("Press keys: Enter", "Tryck: Enter").to_string()];
                self.pending_approval = Some(PendingApproval {
                    prompt: ApprovalPrompt {
                        title: t("Approve send / submit action?", "Godkänn att skicka?").into(),
                        reason: tf!("In {}", "I {}", "Outlook"),
                        items: items
                            .into_iter()
                            .map(|summary| executor::ApprovalItem { summary, cost_tag: Some("send".into()) })
                            .collect(),
                        reply: {
                            // Nobody waits for the answer, but the question stays up.
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            std::mem::forget(rx);
                            tx
                        },
                    },
                    shown_at: Instant::now(),
                    visible_since: None,
                    read: false,
                    said_yes: false,
                });
            }
            "mic" => {
                self.mic_test = MicTest::Done(Ok(
                    t("Can you hear what I say?", "Hör du vad jag säger?").to_string(),
                ));
            }
            "try" => self.tried = [Tried::Worked, Tried::No],
            _ => {}
        }
    }
}

/// Headless pure-Rust smoke/self-check mode (`Glide.exe --check`).
fn run_headless_check() -> i32 {
    let t0 = Instant::now();
    glide_core::system::set_dpi_aware();
    let mons = glide_core::system::enum_monitors();
    let dpapi_ok = glide_core::system::dpapi_encrypt("glide-smoke-token")
        .and_then(|c| glide_core::system::dpapi_decrypt(&c))
        .map(|p| p == "glide-smoke-token")
        .unwrap_or(false);
    let capture_ms = if let Some(&m) = mons.first() {
        let tc = Instant::now();
        glide_core::system::capture_monitor_jpeg(m, 70)
            .ok()
            .map(|url| (tc.elapsed().as_secs_f64() * 1000.0, url.len()))
    } else {
        None
    };
    let local_cmd_ok = glide_core::commands::parse_local("öppna anteckningar", "sv").is_some()
        && glide_core::commands::parse_local("scroll down", "en").is_some()
        && glide_core::numbers_cmd::number_command("visa nummer", false, "sv").is_some();
    let icon_ok = decode_app_icon().is_some();
    let uia_found = servers::UiaClient::find_binary().is_some();
    let whisper_found = servers::WhisperManager::is_bundled();
    let mics = audio_io::list_input_devices().len();

    let report = serde_json::json!({
        "app": "Glide",
        "version": env!("CARGO_PKG_VERSION"),
        "runtime": "pure-rust",
        "electron": false,
        "monitors": mons.len(),
        "microphones": mics,
        "dpapi_ok": dpapi_ok,
        "capture_ok": capture_ms.is_some(),
        "capture_ms": capture_ms.map(|(ms, _)| (ms * 10.0).round() / 10.0),
        "capture_bytes": capture_ms.map(|(_, len)| len),
        "local_cmd_ok": local_cmd_ok,
        "overlay_supported": cfg!(windows),
        "icon_ok": icon_ok,
        "uia_helper_found": uia_found,
        "whisper_bundled": whisper_found,
        "total_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());

    if dpapi_ok && capture_ms.is_some() && local_cmd_ok && icon_ok {
        0
    } else {
        1
    }
}

fn main() -> eframe::Result<()> {
    config::take_key_from_environment();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check" || a == "--smoke") {
        std::process::exit(run_headless_check());
    }
    let allow_capture = args.iter().any(|a| a == "--allow-capture");
    let start_in_tray = args.iter().any(|a| a == "--tray");
    // Only a look at one of the pages, beside the one that runs.
    let only_a_look = args.iter().any(|a| a.starts_with("--preview"));
    if !only_a_look && !glide_core::system::is_the_only_one(ONLY_ONE) {
        return Ok(());
    }
    let preview = args.iter().find_map(|a| a.strip_prefix("--preview=")).map(str::to_string);
    let start_view_override = if args.iter().any(|a| a == "--preview-bar") {
        Some(ActiveView::Bar)
    } else if args.iter().any(|a| a == "--preview-settings") {
        Some(ActiveView::SettingsRoot)
    } else if args.iter().any(|a| a == "--preview-welcome") {
        Some(ActiveView::SetupWelcome)
    } else {
        preview.as_deref().and_then(preview_view)
    };

    glide_core::system::set_dpi_aware();
    let mut cfg = AppConfig::load();
    // To look at every page in both languages: `--preview=voice --language=sv`.
    match args.iter().find_map(|a| a.strip_prefix("--language=")) {
        Some("sv") => cfg.language = Language::Sv,
        Some("en") => cfg.language = Language::En,
        _ => {}
    }
    glide_core::lang::set_swedish(cfg.shows_swedish());

    let dpi_scale = glide_core::system::primary_dpi_scale();
    let mons = glide_core::system::enum_monitors();
    let primary = mons.first().copied();
    let logical_center_x = primary
        .map(|m| (m.work_x as f32 + (m.work_width as f32) * 0.5) / dpi_scale)
        .unwrap_or(960.0);
    let logical_top_y = primary
        .map(|m| (m.work_y as f32) / dpi_scale + 20.0)
        .unwrap_or(20.0);

    let starts_setup = start_view_override == Some(ActiveView::SetupWelcome)
        || (start_view_override.is_none() && cfg.needs_setup());
    let (init_w, init_h) = if starts_setup {
        (SETUP_W, SETUP_H)
    } else if start_view_override == Some(ActiveView::SettingsRoot) {
        (BAR_SHEET_W, BAR_H + 362.0)
    } else {
        (BAR_IDLE_W, BAR_H)
    };

    let init_pos = egui::pos2(
        (logical_center_x - init_w * 0.5).max(12.0),
        if starts_setup {
            logical_top_y + 84.0
        } else {
            logical_top_y
        },
    );

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Glide")
        .with_inner_size([init_w, init_h])
        .with_position(init_pos)
        .with_decorations(false)
        .with_always_on_top()
        .with_visible(!start_in_tray || starts_setup)
        // Win+D and Win+M would take it away too, and a question with it.
        .with_minimize_button(false)
        .with_resizable(false);

    if let Some((rgba, width, height)) = decode_app_icon() {
        viewport = viewport.with_icon(Arc::new(egui::IconData {
            rgba,
            width,
            height,
        }));
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Glide",
        options,
        Box::new(move |cc| {
            let mut app = GlideApp::new(
                cc,
                cfg,
                vec2(init_w, init_h),
                allow_capture,
                start_view_override,
            );
            if let Some(name) = preview {
                app.fill_preview(&name);
            }
            Ok(Box::new(app))
        }),
    )
}

/// Pure window-size computation — intentionally independent of pointer hover so
/// hovering the bar can NEVER trigger a resize/reposition oscillation loop.
fn compute_window_size(
    view: ActiveView,
    row_below: bool,
    has_input_or_numbers: bool,
    reply_len: usize,
    has_error: bool,
    can_go_on: bool,
) -> egui::Vec2 {
    let row_h = if row_below { WRITE_H } else { 0.0 };
    match view {
        ActiveView::SetupWelcome
        | ActiveView::SetupKey
        | ActiveView::SetupMic
        | ActiveView::SetupTry => vec2(SETUP_W, SETUP_H),
        ActiveView::Bar => {
            let w = match row_below {
                true => BAR_SHEET_W,
                false if has_input_or_numbers => BAR_TYPING_W,
                false => BAR_IDLE_W,
            };
            vec2(w, BAR_H + row_h)
        }
        ActiveView::Reply => {
            let least = if has_error { 0.0 } else { 2.0 };
            let lines = (reply_len as f32 / 46.0).ceil().clamp(least, 12.0);
            let err_h = if has_error { 54.0 } else { 0.0 };
            let go_h = if has_error && can_go_on { 40.0 } else { 0.0 };
            let h = (BAR_H + 30.0 + lines * 20.0 + err_h).clamp(112.0, 320.0) + go_h + row_h;
            vec2(BAR_SHEET_W, h)
        }
        ActiveView::Approval => vec2(BAR_SHEET_W, 214.0),
        ActiveView::SettingsRoot => vec2(BAR_SHEET_W, BAR_H + 362.0 + row_h),
        ActiveView::SettingsKey => vec2(BAR_SHEET_W, 344.0),
        ActiveView::SettingsVoice => vec2(BAR_SHEET_W, 398.0),
        ActiveView::SettingsAskBefore => vec2(BAR_SHEET_W, 386.0),
        // Room for Automatic and three screens.
        ActiveView::SettingsScreen => vec2(BAR_SHEET_W, 296.0),
        ActiveView::SettingsShortcut => vec2(BAR_SHEET_W, 252.0),
        ActiveView::SettingsMore => vec2(BAR_SHEET_W, 408.0),
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    #[test]
    fn a_long_question_gets_more_room_and_then_scrolls() {
        assert_eq!(approval_text_height("Click at (1, 2)"), 20.0);
        assert_eq!(approval_text_height("In Mail\nPress keys: Enter"), 40.0);
        assert_eq!(approval_text_height(&"ö".repeat(100)), 60.0);
        assert_eq!(approval_text_height(&"a\n".repeat(5000)), 180.0);
    }

    #[test]
    fn bar_size_is_stable_and_never_oscillates_on_hover() {
        let bar = |row_below, input| compute_window_size(ActiveView::Bar, row_below, input, 0, false, false);
        assert_eq!(bar(false, false), vec2(BAR_IDLE_W, BAR_H));
        // Hover is not even a parameter of compute_window_size, guaranteeing zero hover oscillation.
        assert_eq!(bar(false, true), vec2(BAR_TYPING_W, BAR_H));
        // There is always room to write while Glide works, and writing doesn't move anything.
        assert_eq!(bar(true, false), vec2(BAR_SHEET_W, BAR_H + WRITE_H));
        assert_eq!(bar(true, true), bar(true, false));
    }

    #[test]
    fn work_is_shown_even_with_the_microphone_on() {
        assert_eq!(bar_mode(WaveMode::Acting, true), BarMode::Busy);
        assert_eq!(bar_mode(WaveMode::Thinking, false), BarMode::Busy);
        assert_eq!(bar_mode(WaveMode::Speaking, true), BarMode::Listening);
        assert_eq!(bar_mode(WaveMode::Listening, true), BarMode::Listening);
        assert_eq!(bar_mode(WaveMode::Idle, false), BarMode::Idle);
    }

    #[test]
    fn the_things_to_try_are_built_in_commands() {
        for (words, language) in [("Open Notepad", "en"), ("Öppna Anteckningar", "sv")] {
            assert!(glide_core::commands::parse_local(words, language).is_some(), "{words}");
        }
        for (words, language) in [("Show numbers", "en"), ("Visa nummer", "sv"), ("Visa nummer", "auto")] {
            assert!(glide_core::numbers_cmd::number_command(words, false, language).is_some(), "{words}");
        }
    }

    /// Glide's window without the window: what happens in it, and what it tells the runtime.
    /// Hide it with `visible` only. `toggle_visibility` brings a real window forward.
    struct Bar {
        ctx: egui::Context,
        app: GlideApp,
        commands: tokio::sync::mpsc::UnboundedReceiver<AppCommand>,
        events: mpsc::Sender<UiEvent>,
        time: f64,
    }

    impl Bar {
        fn new() -> Self {
            let (cmd_tx, commands) = tokio::sync::mpsc::unbounded_channel();
            let (events, ui_rx) = mpsc::channel();
            let runtime = RuntimeHandle {
                cmd_tx,
                cancel_flag: Default::default(),
                audio_level: Default::default(),
                last_target_hwnd: Default::default(),
                person: Default::default(),
                worker: Default::default(),
                mic: tokio::sync::mpsc::unbounded_channel().0,
                overlay: crate::overlay::OverlayHandle::spawn(false),
            };
            let ctx = egui::Context::default();
            apply_theme(&ctx);
            // The language is the same for all tests that run at the same time.
            let cfg = AppConfig { language: Language::En, ..Default::default() };
            // No window has this number.
            let app = GlideApp { own_hwnd: 1, ..GlideApp::bare(cfg, runtime, ui_rx, ActiveView::Bar) };
            let mut bar = Self { ctx, app, commands, events, time: 0.0 };
            bar.frame(vec![]);
            bar
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.app.current_size)),
                time: Some(self.time),
                focused: self.app.visible,
                events,
                ..Default::default()
            };
            let app = &mut self.app;
            self.ctx.clone().run(input, |ctx| eframe::App::update(app, ctx, &mut eframe::Frame::_new_kittest()))
        }

        /// The runtime tells the window something.
        fn hears(&mut self, event: UiEvent) {
            self.events.send(event).unwrap();
            self.frame(vec![]);
        }

        fn status(&mut self, text: &str, wave: WaveMode) {
            self.hears(UiEvent::Status { text: text.into(), wave });
        }

        fn press(&mut self, key: egui::Key, text: &str) {
            let key = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
            let text = (!text.is_empty()).then(|| egui::Event::Text(text.into()));
            self.frame([Some(key(true)), text, Some(key(false))].into_iter().flatten().collect());
        }

        /// Write as fast as frames are drawn.
        fn write(&mut self, words: &str) {
            for c in words.chars() {
                match c {
                    ' ' => self.press(egui::Key::Space, " "),
                    '\n' => self.press(egui::Key::Enter, ""),
                    c => drop(self.frame(vec![egui::Event::Text(c.into())])),
                }
            }
        }

        fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }

        fn click(&mut self, pos: Pos2) {
            self.button(pos, true);
            self.button(pos, false);
        }

        /// The same as `frame`, for a window that is somewhere on the made-up screens, which
        /// are 2048 and 1536 points wide at 125 %. It goes where it asks to.
        fn at(&mut self, place: &mut Pos2, events: Vec<UiEvent>) -> Rect {
            self.app.monitors = crate::made_up::SCREENS.to_vec();
            events.into_iter().for_each(|event| self.events.send(event).unwrap());
            for _ in 0..3 {
                self.time += 0.05;
                let outer = Rect::from_min_size(*place, self.app.current_size);
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, outer.size())),
                    time: Some(self.time),
                    focused: true,
                    ..Default::default()
                };
                let viewport = egui::ViewportInfo { outer_rect: Some(outer), native_pixels_per_point: Some(1.25), ..Default::default() };
                input.viewports.insert(egui::ViewportId::ROOT, viewport);
                let app = &mut self.app;
                let out = self.ctx.clone().run(input, |ctx| eframe::App::update(app, ctx, &mut eframe::Frame::_new_kittest()));
                for command in &out.viewport_output[&egui::ViewportId::ROOT].commands {
                    if let egui::ViewportCommand::OuterPosition(to) = command {
                        *place = *to;
                    }
                }
            }
            Rect::from_min_size(*place, self.app.current_size)
        }

        /// A question comes up. Returns where the answer goes.
        fn asks(&mut self) -> tokio::sync::oneshot::Receiver<bool> {
            let (reply, answer) = tokio::sync::oneshot::channel();
            let items = vec![executor::ApprovalItem { summary: "Tryck: Enter".into(), cost_tag: Some("send".into()) }];
            self.hears(UiEvent::ApprovalNeeded(ApprovalPrompt { title: "Skicka?".into(), reason: String::new(), items, reply }));
            answer
        }

        /// The texts in the window, where they are and whether they are cut.
        fn texts(&mut self) -> Vec<(String, Rect, bool)> {
            let drawn = self.frame(vec![]).shapes.into_iter();
            drawn.filter_map(|s| match s.shape {
                egui::Shape::Text(text) => Some((text.galley.job.text.clone(), text.visual_bounding_rect(), text.galley.elided)),
                _ => None,
            }).collect()
        }

        /// What the window has told the runtime since the last time.
        fn told(&mut self) -> Vec<String> {
            let name = |command| match command {
                AppCommand::SendPrompt(words) => words,
                AppCommand::StopAll => "(stop)".into(),
                AppCommand::ClearDrawing => "(no drawing)".into(),
                AppCommand::ToggleMic | AppCommand::Talk(_) => "(microphone)".into(),
                AppCommand::SelectScreen(to_show) => format!("(show {to_show:?})"),
                _ => "(something else)".into(),
            };
            std::iter::from_fn(|| self.commands.try_recv().ok()).map(name).collect()
        }
    }

    #[test]
    fn all_of_the_bar_is_on_the_screen_wherever_someone_puts_it() {
        let working = || UiEvent::Status { text: "Klickar".into(), wave: WaveMode::Acting };
        let ready = || UiEvent::Status { text: "Redo".into(), wave: WaveMode::Idle };
        // Just above the taskbar, which begins at 1104.
        let mut bar = Bar::new();
        let mut place = Pos2::new(900.0, 1104.0 - BAR_H);
        let before = bar.at(&mut place, vec![]);
        let during = bar.at(&mut place, vec![working()]);
        assert!(during.height() > before.height() && during.bottom() <= 1104.0, "{during:?}");
        let after = bar.at(&mut place, vec![ready()]);
        assert!(after.min.distance(before.min) < 2.0, "it goes back to where they put it: {before:?} and {after:?}");
        // Up to the right. Stop is at the right end.
        let mut bar = Bar::new();
        let mut place = Pos2::new(2048.0 - BAR_IDLE_W, 20.0);
        let during = bar.at(&mut place, vec![working()]);
        assert!(during.right() <= 2048.0, "{during:?}");
        // Someone moves it while it's larger, and then that is the place.
        place = Pos2::new(500.0, 300.0);
        let after = bar.at(&mut place, vec![ready()]);
        assert!((after.center().x - (500.0 + during.width() * 0.5)).abs() < 2.0 && after.top() == 300.0, "{after:?}");
    }

    #[test]
    fn a_window_goes_to_the_nearest_place_with_room() {
        use glide_core::system::MonitorRect;
        let left = MonitorRect { index: 0, primary: false, x: -1920, y: 0, width: 1920, height: 1080, work_x: -1920, work_y: 0, work_width: 1920, work_height: 1040 };
        let main = MonitorRect { index: 1, primary: true, x: 0, work_x: 0, ..left };
        let fits = |x: f32, y: f32| on_the_screen(Rect::from_min_size(Pos2::new(x, y), vec2(500.0, 200.0)), 1.0, &[main, left]);
        assert_eq!(fits(100.0, 50.0), Pos2::new(100.0, 50.0));
        assert_eq!(fits(1700.0, 950.0), Pos2::new(1420.0, 840.0), "the taskbar is below 1040");
        assert_eq!(fits(-1100.0, 20.0), Pos2::new(-1100.0, 20.0), "a screen to the left is as good as any");
        assert_eq!(fits(-100.0, 20.0), Pos2::new(0.0, 20.0));
        // That screen has been unplugged.
        assert_eq!(on_the_screen(Rect::from_min_size(Pos2::new(-1100.0, 20.0), vec2(500.0, 200.0)), 1.0, &[main]), Pos2::new(0.0, 20.0));
    }

    #[test]
    fn own_instructions_are_kept_however_someone_leaves_the_page() {
        for leaves in [egui::Key::Escape, egui::Key::Tab] {
            let mut bar = Bar::new();
            bar.app.open_settings();
            bar.app.view = ActiveView::SettingsMore;
            (0..3).for_each(|_| drop(bar.frame(vec![])));
            let hint = bar.texts().into_iter().find(|(text, ..)| text.starts_with("How Glide should work")).unwrap().1;
            bar.click(hint.center());
            bar.write("Call me Anna");
            assert_eq!(bar.app.draft_cfg.instructions, "Call me Anna");
            bar.press(leaves, "");
            bar.frame(vec![]);
            assert_eq!(bar.app.cfg.instructions.trim_end(), "Call me Anna", "{leaves:?}");
        }
    }

    #[test]
    fn what_goes_wrong_while_settings_are_open_is_shown_afterwards() {
        let mut bar = Bar::new();
        bar.app.open_settings();
        bar.hears(UiEvent::Error("Google didn’t answer".into()));
        assert_eq!(bar.app.view, ActiveView::SettingsRoot);
        bar.press(egui::Key::Escape, "");
        assert_eq!(bar.app.view, ActiveView::Reply);
        assert!(bar.texts().iter().any(|(text, ..)| text.contains("didn’t answer")));
        // Only once.
        bar.app.open_settings();
        bar.press(egui::Key::Escape, "");
        assert_eq!(bar.app.view, ActiveView::Bar);
    }

    /// No voice can approve anything (ASK-1).
    #[test]
    fn a_spoken_yes_only_shows_what_to_press() {
        let mut bar = Bar::new();
        let mut answer = bar.asks();
        bar.hears(UiEvent::SaidYes);
        assert!(bar.texts().iter().any(|(text, ..)| text.contains("Your voice can’t allow it")));
        assert!(answer.try_recv().is_err(), "nobody has pressed anything");
    }

    #[test]
    fn someone_who_goes_on_writing_after_enter_never_presses_a_button() {
        let mut bar = Bar::new();
        // The first letter comes in the very next frame.
        bar.write("öppna Word\noch ");
        assert_eq!(bar.told(), ["öppna Word"]);
        assert!(!bar.app.runtime.person.new_words.load(Ordering::SeqCst), "there was nothing to end");
        bar.hears(UiEvent::ReplyReset);
        bar.status("Tänker…", WaveMode::Thinking);
        bar.write("skriv hej");
        assert!(bar.told().is_empty(), "a space pressed Stop");
        assert_eq!(bar.app.prompt_input, "och skriv hej");
        bar.write("\n\n");
        assert_eq!(bar.told(), ["och skriv hej"], "and Enter sends it, once");
        assert!(bar.app.runtime.person.new_words.load(Ordering::SeqCst), "Glide's steps end, so that it's read");
    }

    #[test]
    fn what_is_written_during_work_is_sent_and_never_turns_the_microphone_on() {
        let mut bar = Bar::new();
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        let line = Pos2::new(120.0, BAR_H + 15.0);
        bar.button(line, true);
        assert!(bar.app.runtime.person.busy(), "Glide waits as soon as the button is down");
        bar.button(line, false);
        bar.write("och till");
        // Glide gets done before the person does.
        bar.status("Redo", WaveMode::Idle);
        bar.write(" Johan");
        assert_eq!(bar.app.prompt_input, "och till Johan");
        bar.write("\n");
        assert_eq!(bar.told(), ["och till Johan"]);
    }

    #[test]
    fn the_bar_that_comes_up_during_work_can_be_written_in() {
        let mut bar = Bar::new();
        bar.app.visible = false;
        // Someone was on their way to a button with Tab before.
        bar.ctx.memory_mut(|m| m.request_focus(egui::Id::new("a button")));
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        let ctx = bar.ctx.clone();
        bar.app.show_window(&ctx);
        assert!(bar.app.runtime.person.busy(), "Glide waits before the window has come forward");
        bar.frame(vec![]);
        assert!(bar.app.runtime.person.busy());
        bar.write("nej, till Johan\n");
        assert_eq!(bar.told(), ["nej, till Johan"]);
        assert!(!bar.app.runtime.person.busy(), "and goes on when it's sent");
    }

    #[test]
    fn what_is_written_while_glide_listens_goes_into_the_conversation() {
        let mut bar = Bar::new();
        bar.hears(UiEvent::MicState(true));
        bar.status("Gemini Live lyssnar…", WaveMode::Listening);
        // Ctrl was let go before Space.
        bar.write("  ");
        assert!(bar.told().is_empty() && bar.app.prompt_input.is_empty());
        bar.write("skriv till Anna\n");
        assert_eq!(bar.told(), ["skriv till Anna"]);
        assert!(bar.app.runtime.person.new_words.load(Ordering::SeqCst), "an app may be on its way up");
        // The bar changes all the time in a conversation.
        bar.write("nej ");
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        bar.write("till ");
        bar.status("Pratar…", WaveMode::Speaking);
        bar.write("Johan\n");
        assert_eq!(bar.told(), ["nej till Johan"]);
        assert!(bar.app.mic_active);
    }

    #[test]
    fn wherever_someone_has_clicked_the_words_end_up_in_the_line() {
        let mut bar = Bar::new();
        let (sail, right_end) = (Pos2::new(20.0, 23.0), |bar: &Bar| Pos2::new(bar.app.current_size.x - 23.0, 23.0));
        bar.click(sail);
        bar.write("ett ");
        bar.click(right_end(&bar));
        assert_eq!(bar.told(), ["(microphone)"]);
        bar.hears(UiEvent::MicState(true));
        bar.write("två ");
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        bar.click(right_end(&bar));
        assert_eq!(bar.told(), ["(stop)"]);
        bar.write("tre ");
        let _answer = bar.asks();
        bar.click(right_end(&bar));
        bar.write("fyra");
        assert_eq!(bar.app.prompt_input, "ett två tre fyra");
        // Tab goes to the strip to drag Glide by and then to Stop, and there a space is meant.
        bar.told();
        for _ in 0..2 {
            bar.press(egui::Key::Tab, "");
            bar.frame(vec![]);
        }
        bar.write(" ");
        assert_eq!(bar.told(), ["(stop)"]);
    }

    /// Stop ends everything. This only turns the microphone off, or on.
    #[test]
    fn the_microphone_has_a_button_of_its_own_beside_stop() {
        let switch = |bar: &Bar| Pos2::new(bar.app.current_size.x - MIC_FROM_RIGHT, BAR_H / 2.0);
        let mut bar = Bar::new();
        bar.hears(UiEvent::MicState(true));
        for (text, wave) in [("Gemini Live lyssnar…", WaveMode::Listening), ("Klickar på ”Ny”", WaveMode::Acting)] {
            bar.status(text, wave);
            let place = switch(&bar);
            bar.click(place);
            assert_eq!(bar.told(), ["(microphone)"], "{text}");
        }
        bar.hears(UiEvent::MicState(false));
        assert!(bar.app.mode() == BarMode::Busy, "it goes on");
        let place = switch(&bar);
        bar.click(place);
        assert_eq!(bar.told(), ["(microphone)"], "and on again");
        // The keys for it. Someone who holds them down means it once.
        let ctrl_d = |pressed| egui::Event::Key { key: egui::Key::D, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::COMMAND };
        bar.write("hej ");
        // egui knows by itself that a key that hasn't been let go is only held down.
        (0..3).for_each(|_| drop(bar.frame(vec![ctrl_d(true)])));
        assert_eq!((bar.told(), bar.app.prompt_input.as_str()), (vec!["(microphone)".to_string()], "hej "));
        bar.frame(vec![ctrl_d(false)]);
        bar.frame(vec![ctrl_d(true)]);
        assert_eq!(bar.told(), ["(microphone)"]);
        bar.frame(vec![ctrl_d(false)]);
        bar.app.open_settings();
        bar.frame(vec![ctrl_d(true)]);
        assert!(bar.told().is_empty(), "nobody would see that it's on");
    }

    #[test]
    fn a_question_brings_glide_back_and_only_its_red_square_stops_everything() {
        for stops in [true, false] {
            let mut bar = Bar::new();
            bar.app.visible = false;
            let mut answer = bar.asks();
            assert!(bar.app.visible);
            let no = bar.texts().into_iter().find(|(text, ..)| text == "Don’t do it").unwrap().1;
            bar.click(if stops { Pos2::new(BAR_SHEET_W - 23.0, BAR_H / 2.0) } else { no.center() });
            assert_eq!(answer.try_recv(), Ok(false));
            assert_eq!(bar.told(), if stops { vec!["(stop)"] } else { vec![] });
            // With this set, the runtime takes the answer for a Stop and not for a no.
            assert_eq!(bar.app.runtime.cancel_flag.load(Ordering::SeqCst), stops);
            assert!(bar.app.view == ActiveView::Bar);
        }
    }

    #[test]
    fn escape_takes_a_drawing_away_and_leaves_the_line_to_write_on() {
        let mut bar = Bar::new();
        bar.hears(UiEvent::ReplyComplete("Där.".into()));
        bar.press(egui::Key::Escape, "");
        assert_eq!(bar.told(), ["(no drawing)"]);
        assert!(bar.app.view == ActiveView::Bar);
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        bar.press(egui::Key::Escape, "");
        assert_eq!(bar.told(), ["(no drawing)", "(stop)"]);
        bar.write("nej");
        assert_eq!(bar.app.prompt_input, "nej");
    }

    #[test]
    fn a_reason_that_is_too_long_for_the_line_gets_a_row_of_its_own() {
        let mut bar = Bar::new();
        bar.hears(UiEvent::MicState(true));
        // All of these stand in the line, in both languages.
        let listening = ["Gemini Live listening…", "Gemini Live lyssnar…", "Gemini Live connected", "Gemini Live är ansluten"];
        for short in listening.into_iter().chain(["Hörde: Öppna Word."]) {
            bar.status(short, WaveMode::Listening);
            assert_eq!(bar.app.current_size, vec2(BAR_LISTEN_W, BAR_H), "{short}");
            let line = bar.texts().into_iter().find(|(text, ..)| text == short).unwrap().1;
            assert!(line.right() < BAR_LISTEN_W - 126.0, "{short} is cut at the wave: {line:?}");
        }
        for view in [ActiveView::Bar, ActiveView::Reply] {
            bar.app.view = view;
            for why in ["det syns inte där", "det syns inte att det är det som finns där"] {
                let long = &format!("Klickade inte på ”Skicka”: {why}");
                bar.status(long, WaveMode::Listening);
                let (_, row, cut) = bar.texts().into_iter().find(|(text, ..)| text == long).unwrap();
                assert!(!cut && row.top() > BAR_H - 6.0 && row.bottom() < BAR_H + WRITE_H, "{row:?}");
                assert!(bar.texts().iter().any(|(text, ..)| text == executor::listening()), "the line goes on saying what it's for");
            }
            assert_eq!(bar.app.current_size.x, BAR_SHEET_W);
        }
        assert_eq!(bar.app.current_size.y, compute_window_size(ActiveView::Reply, false, false, 0, false, false).y + WRITE_H);
    }

    #[test]
    fn a_bar_that_nobody_sees_seldom_draws() {
        let mut bar = Bar::new();
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        let waits = |bar: &mut Bar| bar.frame(vec![]).viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        // egui draws twice when something has changed.
        waits(&mut bar);
        assert!(waits(&mut bar) <= Duration::from_millis(33));
        bar.app.visible = false;
        waits(&mut bar);
        assert!(waits(&mut bar) > CONCEALED_FRAME / 2, "work goes on, but nobody sees the spinner");
    }

    /// The AI may look at another screen than the one that is chosen in Settings.
    #[test]
    fn the_chosen_screen_stays_chosen() {
        let mut bar = Bar::new();
        for cfg in [&mut bar.app.cfg, &mut bar.app.draft_cfg] {
            (cfg.follow_screen, cfg.screen_index) = (false, 0);
        }
        bar.hears(UiEvent::MonitorsUpdated(crate::made_up::SCREENS.to_vec(), 1));
        assert_eq!((bar.app.selected_screen, bar.app.chosen_screen()), (1, 0));
        assert_eq!((bar.app.cfg.screen_index, bar.app.draft_cfg.screen_index), (0, 0), "it's saved with the next setting");
    }

    fn two_screens() -> UiEvent {
        UiEvent::MonitorsUpdated(crate::made_up::SCREENS.to_vec(), 0)
    }

    /// A laptop gets one more screen while Glide is hidden, and then they hold the shortcut and talk. What Google sees from
    /// now on can't be something that they are told in the middle of a sentence, and that the first answer wipes out.
    #[test]
    fn nobody_is_told_about_all_screens_while_they_hold_the_shortcut_to_talk() {
        let mut bar = Bar::new();
        bar.app.cfg.set_api_key("AIza-test-12345").unwrap();
        bar.app.visible = false;
        bar.hears(two_screens());
        assert!(bar.told().is_empty() && bar.app.cfg.all_screens.is_none(), "nobody sees it");
        // They hold it for as long as it takes to talk.
        bar.app.held_since = Instant::now().checked_sub(HOLD_TO_TALK);
        bar.frame(vec![]);
        bar.hears(UiEvent::MicState(true));
        bar.status("Hörde: Vad är det här?", WaveMode::Listening);
        // The AI answers.
        bar.hears(UiEvent::ReplyReset);
        bar.hears(UiEvent::ReplyDelta("Det är en faktura.".into()));
        let (told, shows) = (bar.told(), bar.app.reply_text.clone());
        assert!(!told.contains(&"(show All)".to_string()) || shows.contains("all your screens"), "Google sees all of them, and they see “{shows}”: {told:?}");
    }

    /// On a PC with one screen, “Automatic” is what is suggested, and nobody has said anything about others by pressing it.
    #[test]
    fn someone_who_chose_automatic_with_one_screen_hears_about_all_screens_later() {
        let mut bar = Bar::new();
        bar.app.cfg.set_api_key("AIza-test-12345").unwrap();
        bar.app.draft_cfg = bar.app.cfg.clone();
        bar.hears(UiEvent::MonitorsUpdated(crate::made_up::SCREENS[..1].to_vec(), 0));
        bar.app.view = ActiveView::SettingsScreen;
        let texts = bar.texts();
        assert!(!texts.iter().any(|(text, ..)| text == "All screens"), "it isn't offered: {texts:?}");
        let automatic = texts.iter().find(|(text, ..)| text == "Automatic").unwrap().1;
        bar.click(automatic.center());
        assert_eq!(bar.told(), ["(show InUse)"]);
        // Later, one more is plugged in.
        bar.app.view = ActiveView::Bar;
        bar.hears(two_screens());
        assert_eq!(bar.told(), ["(show All)"], "they never hear about it: {:?}", bar.app.cfg.all_screens);
    }

    /// Every row can be seen, also with four screens.
    #[test]
    fn there_is_room_for_every_screen_in_settings() {
        for n in 1..=4 {
            let mut bar = Bar::new();
            let mons = (0..n).map(|index| MonitorRect { index, ..crate::made_up::SCREENS[index.min(1)] }).collect();
            bar.hears(UiEvent::MonitorsUpdated(mons, 0));
            bar.app.view = ActiveView::SettingsScreen;
            bar.frame(vec![]);
            let texts = bar.texts();
            let size = bar.app.current_size;
            let below: Vec<_> = texts.iter().filter(|(text, place, cut)| !text.is_empty() && (*cut || place.bottom() > size.y - 4.0 || place.right() > size.x)).collect();
            assert!(below.is_empty(), "{n}: {size:?} {below:?}");
        }
    }

    /// Google never sees more of the PC than people know about.
    #[test]
    fn someone_is_told_before_google_sees_all_screens() {
        let two = || UiEvent::MonitorsUpdated(crate::made_up::SCREENS.to_vec(), 0);
        let mut bar = Bar::new();
        bar.app.cfg.set_api_key("AIza-test-12345").unwrap();
        bar.hears(UiEvent::MonitorsUpdated(crate::made_up::SCREENS[..1].to_vec(), 0));
        assert!(bar.told().is_empty() && bar.app.cfg.all_screens.is_none(), "there is only one");
        // One more is plugged in, in the middle of something.
        bar.status("Klickar på ”Ny”", WaveMode::Acting);
        bar.hears(two());
        assert!(bar.told().is_empty() && !bar.app.cfg.shows_all_screens());
        bar.status("Redo", WaveMode::Idle);
        assert_eq!(bar.told(), ["(show All)"]);
        assert!(bar.app.view == ActiveView::Reply && bar.app.reply_text.contains("all your screens"));
        assert!(bar.app.cfg.shows_all_screens() && bar.app.draft_cfg.shows_all_screens(), "it's saved with the next setting");
        // Only once.
        bar.app.view = ActiveView::Bar;
        bar.hears(two());
        assert!(bar.told().is_empty() && bar.app.view == ActiveView::Bar);

        // Nor does it change what someone has chosen.
        for chosen in [ToShow::InUse, ToShow::One(1)] {
            let mut bar = Bar::new();
            bar.app.cfg.set_api_key("AIza-test-12345").unwrap();
            bar.app.cfg.choose(chosen, 2);
            bar.hears(two());
            assert!(bar.told().is_empty() && !bar.app.cfg.shows_all_screens(), "{chosen:?}");
        }
        // Those who set up Glide now read it where they give their key.
        let mut bar = Bar::new();
        bar.app.view = ActiveView::SetupKey;
        bar.hears(two());
        assert!(bar.texts().iter().any(|(text, ..)| text.contains("all your screens")));
        bar.app.draft_key_input = "AIza-test-12345".into();
        assert!(bar.app.use_key() && bar.app.cfg.shows_all_screens());
    }

    /// “Prova” in the setup goes wrong. Much later, someone opens Settings and closes them.
    #[test]
    fn an_old_failure_in_the_setup_shows_no_empty_answer_later() {
        let mut bar = Bar::new();
        bar.app.view = ActiveView::SetupTry;
        bar.app.tried[0] = Tried::Running;
        bar.hears(UiEvent::Error("There’s no app called “Notepad” on this PC.".into()));
        // “Done”.
        bar.app.error_text = None;
        bar.app.view = ActiveView::Bar;
        bar.frame(vec![]);
        bar.app.open_settings();
        bar.press(egui::Key::Escape, "");
        assert!(bar.app.view == ActiveView::Bar, "{:?}", bar.app.view);
    }
}
