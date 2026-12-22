#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_io;
mod config;
mod draw;
mod executor;
mod live_duplex;
mod models;
mod overlay;
mod providers;
mod servers;
mod theme;

use glide_core::lang::t;
use glide_core::tf;
use crate::config::{
    AppConfig, CursorSpeed, Language, OverlayStyle, Provider, ReviewMode, SpeechMode,
    GEMINI_LIVE_MODELS, GEMINI_LIVE_VOICES, GEMINI_STT_MODELS,
};
use crate::executor::{AppCommand, ApprovalPrompt, RuntimeHandle, UiEvent};
use crate::theme::{
    text_line, BEACON,
    apply_theme, circle_button, decode_app_icon, draw_beacon_spinner, draw_chevron,
    draw_close_icon, draw_mic_icon, draw_sail_logo, draw_sea_chart_bg, draw_sea_swell,
    draw_sliders_icon, font_mono, font_regular, font_semibold, link_button, primary_button,
    quiet_button, radio_choice_row, segmented_row, settings_nav_row, settings_toggle_row, stop_square_button,
    WaveMode, DEEP, FILL, FILL_HOVER, LINE, OK, PORT, PRIMARY, RADIUS_CARD,
    RADIUS_CONTROL, RADIUS_TILE, SEA, STOP, SURFACE_CARD, SURFACE_TOP, TEXT, TEXT_2, TEXT_3, WARN,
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
const BAR_TYPING_W: f32 = 368.0;
const BAR_SHEET_W: f32 = 392.0;
const BAR_H: f32 = 46.0;
/// The line to write on while Glide works.
const WRITE_H: f32 = 42.0;
/// Holding the shortcut this long means talking, not opening or hiding.
const HOLD_TO_TALK: Duration = Duration::from_millis(350);
/// Nobody talks longer than this, so a lost key release can't keep the microphone on.
const LONGEST_TALK: Duration = Duration::from_secs(60);
const SETUP_W: f32 = 600.0;
const SETUP_H: f32 = 436.0;
const APPROVAL_SETTLE_MS: u64 = 400;
const APPROVAL_TIMEOUT_SECS: f32 = 24.0;

const HOTKEY_CHOICES: [&str; 3] = ["Ctrl+Space", "Alt+Space", "Ctrl+Shift+Space"];

/// All of a provider's models that work in Glide, in Settings → Your AI.
enum ModelList {
    Loading,
    Ready(Vec<String>),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveView {
    Bar,
    Reply,
    Approval,
    SettingsRoot,
    SettingsAi,
    SettingsVoice,
    SettingsAskBefore,
    SettingsScreen,
    SettingsShortcut,
    SettingsMore,
    SetupWelcome,
    SetupChooseAi,
    SetupKey,
    SetupMic,
    SetupTry,
}

/// What the bar shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarMode {
    Idle,
    /// The microphone is on and there is nothing else to tell.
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
    shown_at: Instant,
    /// Every word has been on screen, so it can be allowed (ASK-9).
    read: bool,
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
    let lower = spec.to_ascii_lowercase();
    let mods = if lower.contains("ctrl") && lower.contains("shift") {
        Modifiers::CONTROL | Modifiers::SHIFT
    } else if lower.contains("alt") {
        Modifiers::ALT
    } else {
        Modifiers::CONTROL
    };
    HotKey::new(Some(mods), Code::Space)
}

struct GlideApp {
    cfg: AppConfig,
    draft_cfg: AppConfig,
    draft_key_input: String,
    draft_gemini_key_input: String,
    runtime: RuntimeHandle,
    ui_rx: mpsc::Receiver<UiEvent>,

    own_hwnd: u64,
    visible: bool,
    /// The window to go back to once a hidden Glide has come up with a question.
    give_focus_back: Option<u64>,
    current_size: egui::Vec2,
    _tray: Option<TrayIcon>,
    tray_menu: Option<TrayMenu>,
    hotkey_mgr: Option<GlobalHotKeyManager>,
    active_hotkey: Option<HotKey>,
    hotkey_rx: mpsc::Receiver<GlobalHotKeyEvent>,
    /// The shortcut is down since then.
    held_since: Option<Instant>,
    /// And has turned the microphone on.
    talking: bool,

    prompt_input: String,
    /// When someone last clicked in the line to write on.
    field_clicked: Option<Instant>,
    focus_prompt: bool,
    bar_hovered: bool,
    status_text: String,
    wave_mode: WaveMode,
    mic_active: bool,
    numbers_count: usize,
    monitors: Vec<MonitorRect>,
    selected_screen: usize,
    mic_devices: Vec<String>,

    view: ActiveView,
    reply_text: String,
    error_text: Option<String>,
    /// A request that ended too early, and whether some of it was done.
    unfinished: Option<(String, bool)>,
    mic_test: MicTest,
    tried: [Tried; 2],
    verify_status: Option<Result<String, String>>,
    /// Every model from this provider, once someone asked to see them.
    all_models: Option<(Provider, ModelList)>,
    model_search: String,
    pending_approval: Option<PendingApproval>,
    whisper_dl: Option<(String, u64, u64)>,
    whisper_dl_msg: Option<Result<String, String>>,
    gemini_voice_key_msg: Option<Result<String, String>>,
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
        let runtime = executor::spawn_runtime(cfg.clone(), ui_tx, repaint, allow_capture);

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
                    .with_tooltip(format!("Glide {}", env!("CARGO_PKG_VERSION")))
                    .with_icon(icon)
                    .build()
                {
                    tray = Some(t);
                }
            }
        }

        // Global hotkey. The runtime hears of it at once, so holding it to talk
        // isn't mistaken for the person taking over the keyboard.
        let (hotkey_tx, hotkey_rx) = mpsc::channel();
        let (person, ctx_hotkey) = (runtime.person.clone(), cc.egui_ctx.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
            person.shortcut.store(ev.state == HotKeyState::Pressed, Ordering::SeqCst);
            let _ = hotkey_tx.send(ev);
            ctx_hotkey.request_repaint();
        }));
        let hotkey_mgr = GlobalHotKeyManager::new().ok();
        let mut active_hotkey = None;
        if let Some(ref mgr) = hotkey_mgr {
            let hk = parse_hotkey(&cfg.hotkey);
            if mgr.register(hk).is_ok() {
                active_hotkey = Some(hk);
            }
        }

        let initial_view = start_view_override.unwrap_or_else(|| {
            if cfg.needs_setup() {
                // Someone whose AI is gone already knows Glide.
                if cfg.old_ai.is_some() {
                    ActiveView::SetupChooseAi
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
        let load_note = cfg.load_note.clone();
        let initial_view = match initial_view {
            ActiveView::Bar if load_note.is_some() => ActiveView::Reply,
            view => view,
        };

        Self {
            draft_cfg: cfg.clone(),
            draft_key_input: String::new(),
            draft_gemini_key_input: String::new(),
            cfg,
            runtime,
            ui_rx,
            own_hwnd,
            visible: true,
            give_focus_back: None,
            current_size: init_size,
            _tray: tray,
            tray_menu,
            hotkey_mgr,
            active_hotkey,
            hotkey_rx,
            held_since: None,
            talking: false,
            prompt_input: String::new(),
            field_clicked: None,
            focus_prompt: initial_view == ActiveView::Bar,
            bar_hovered: false,
            status_text: t("Ready", "Redo").to_string(),
            wave_mode: WaveMode::Idle,
            mic_active: false,
            numbers_count: 0,
            monitors,
            selected_screen,
            mic_devices,
            view: initial_view,
            reply_text: String::new(),
            error_text: load_note,
            unfinished: None,
            mic_test: MicTest::Off,
            tried: [Tried::No, Tried::No],
            verify_status: None,
            all_models: None,
            model_search: String::new(),
            pending_approval: None,
            whisper_dl: None,
            whisper_dl_msg: None,
            gemini_voice_key_msg: None,
        }
    }

    fn save_config_now(&mut self) {
        self.draft_cfg.voice_live = self.draft_cfg.speech_mode == SpeechMode::GeminiLive;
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
        if let Some(ref mgr) = self.hotkey_mgr {
            if let Some(old) = self.active_hotkey.take() {
                let _ = mgr.unregister(old);
            }
            let hk = parse_hotkey(new_spec);
            if mgr.register(hk).is_ok() {
                self.active_hotkey = Some(hk);
            }
        }
    }

    fn track_target_window(&self) {
        let fg = glide_core::system::active_window();
        if fg != 0 && fg != self.own_hwnd && !glide_core::system::is_taskbar_window(fg) {
            self.runtime.last_target_hwnd.store(fg, Ordering::Relaxed);
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.ui_rx.try_recv() {
            match ev {
                UiEvent::Status { text, wave } => {
                    self.status_text = text;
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
                    self.error_text = Some(msg);
                    if self.view == ActiveView::Bar {
                        self.view = ActiveView::Reply;
                    }
                }
                UiEvent::ApprovalNeeded(prompt) => {
                    if let Some(prev) = self.pending_approval.take() {
                        let _ = prev.prompt.reply.send(false);
                    }
                    self.pending_approval = Some(PendingApproval {
                        prompt,
                        shown_at: Instant::now(),
                        read: false,
                    });
                    self.view = ActiveView::Approval;
                    // A question nobody can see would only count as a no.
                    self.show_quietly(ctx);
                }
                UiEvent::MicState(on) => {
                    self.mic_active = on;
                    if !on && matches!(self.mic_test, MicTest::Listening(_)) {
                        self.mic_test = MicTest::Working;
                    }
                    if on {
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
                    // Saved settings carry the screen too. With the chosen one
                    // unplugged, the choice stays for when it's back.
                    let last = mons.len().saturating_sub(1);
                    if self.cfg.screen_index.min(last) != idx {
                        self.cfg.screen_index = idx;
                        self.draft_cfg.screen_index = idx;
                    }
                    self.monitors = mons;
                    self.selected_screen = idx;
                }
                UiEvent::ModelList { provider, result } => {
                    // A late answer for a provider that is no longer shown is dropped.
                    if let Some((shown, list @ ModelList::Loading)) = &mut self.all_models {
                        if *shown == provider {
                            *list = match result {
                                Ok(models) => ModelList::Ready(models),
                                Err(e) => ModelList::Failed(e),
                            };
                        }
                    }
                }
                UiEvent::VerifyResult(res) => {
                    self.verify_status = Some(res);
                }
                UiEvent::DiagnosticReport(report) => {
                    self.reply_text = report;
                    self.error_text = None;
                    self.view = ActiveView::Reply;
                }
                UiEvent::WhisperDownloadProgress {
                    model_id,
                    downloaded,
                    total,
                } => {
                    self.whisper_dl = Some((model_id, downloaded, total));
                    self.whisper_dl_msg = None;
                }
                UiEvent::WhisperDownloadDone { model_id, result } => {
                    self.whisper_dl = None;
                    if result.is_ok() {
                        self.cfg.whisper_model = model_id.clone();
                        self.draft_cfg.whisper_model = model_id;
                    }
                    self.whisper_dl_msg = Some(result);
                }
                UiEvent::WhisperModelDeleted(model_id) => {
                    if self.cfg.whisper_model == model_id {
                        self.cfg.whisper_model = "base-q5_1".to_string();
                        self.draft_cfg.whisper_model = "base-q5_1".to_string();
                    }
                    self.whisper_dl_msg = Some(Ok(t("Model deleted.", "Modellen är borttagen.").to_string()));
                }
            }
        }
    }

    fn poll_system_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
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

        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                self.toggle_visibility(ctx);
            }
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
                    self.show_quietly(ctx);
                    let _ = self.runtime.cmd_tx.send(AppCommand::Talk(true));
                }
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// A tap opens or hides Glide. After a hold, the sentence is finished.
    fn let_go_of_shortcut(&mut self, ctx: &egui::Context) {
        self.runtime.person.shortcut.store(false, Ordering::SeqCst);
        if self.held_since.take().is_none() {
            return;
        }
        if std::mem::take(&mut self.talking) {
            let _ = self.runtime.cmd_tx.send(AppCommand::Talk(false));
        } else {
            self.toggle_visibility(ctx);
        }
    }

    /// Come up without taking the keyboard from the app in front.
    fn show_quietly(&mut self, ctx: &egui::Context) {
        if !self.visible {
            self.visible = true;
            self.give_focus_back = Some(glide_core::system::active_window());
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
    }

    fn toggle_visibility(&mut self, ctx: &egui::Context) {
        if self.visible {
            self.visible = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        } else {
            self.show_window(ctx);
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.track_target_window();
        self.visible = true;
        self.focus_prompt = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn open_settings(&mut self) {
        self.draft_cfg = self.cfg.clone();
        self.draft_key_input.clear();
        self.verify_status = None;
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
        if bar_mode(self.wave_mode, self.mic_active) == BarMode::Busy {
            person.new_words.store(true, Ordering::SeqCst);
        }
        person.writing.store(false, Ordering::SeqCst);
        let _ = self.runtime.cmd_tx.send(request);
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

    fn is_busy(&self) -> bool {
        matches!(
            self.wave_mode,
            WaveMode::Thinking | WaveMode::Acting | WaveMode::Speaking
        )
    }

    fn desired_size(&self) -> egui::Vec2 {
        if let (ActiveView::Approval, Some(pending)) = (self.view, &self.pending_approval) {
            return vec2(BAR_SHEET_W, 188.0 + approval_text_height(&pending.detail()));
        }
        compute_window_size(
            self.view,
            bar_mode(self.wave_mode, self.mic_active),
            !self.prompt_input.is_empty() || self.numbers_count > 0,
            self.reply_text.len(),
            self.error_text.is_some(),
            self.unfinished.is_some(),
        )
    }

    fn sync_window_geometry(&mut self, ctx: &egui::Context) {
        let target = self.desired_size();
        let dw = target.x - self.current_size.x;
        let dh = target.y - self.current_size.y;
        if dw.abs() > 1.0 || dh.abs() > 1.0 {
            let old_w = self.current_size.x;
            self.current_size = target;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));

            // Preserve the user's current horizontal center (in logical points) when width changes.
            if dw.abs() > 1.0 {
                if let Some(outer) = ctx.input(|i| i.viewport().outer_rect) {
                    let center_x = outer.left() + old_w * 0.5;
                    let new_x = (center_x - target.x * 0.5).max(8.0);
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::new(
                        new_x,
                        outer.top(),
                    )));
                }
            }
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

        let mode = bar_mode(self.wave_mode, self.mic_active);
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
            if stop_square_button(&mut child, t("Cancel (Esc)", "Avbryt (Esc)")).clicked() {
                self.resolve_approval(false);
            }
            return;
        }

        if mode == BarMode::Listening {
            // Listening: Sail + smooth filled white/teal sea swell + port-red Stop square
            let wave_rect = Rect::from_min_max(
                Pos2::new(bar_rect.left() + 48.0, bar_rect.top() + 8.0),
                Pos2::new(bar_rect.right() - 48.0, bar_rect.bottom() - 8.0),
            );
            let level = f32::from_bits(self.runtime.audio_level.load(Ordering::Relaxed));
            draw_sea_swell(ui.painter(), wave_rect, time, level, true);

            let stop_rect = Rect::from_center_size(
                Pos2::new(bar_rect.right() - 23.0, bar_rect.center().y),
                vec2(30.0, 30.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(stop_rect));
            if stop_square_button(&mut child, t("Stop listening (Esc)", "Sluta lyssna (Esc)")).clicked() {
                self.runtime.cancel_flag.store(true, Ordering::SeqCst);
                let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
            }
            return;
        }

        if mode == BarMode::Busy {
            // Working: Sail + short status phrase + beacon-teal arc spinner + port-red Stop
            text_line(
                ui.painter(),
                Pos2::new(bar_rect.left() + 48.0, bar_rect.center().y),
                Align2::LEFT_CENTER,
                &self.status_text,
                font_regular(14.5),
                TEXT,
                bar_rect.width() - 48.0 - 78.0,
            );
            draw_beacon_spinner(
                ui.painter(),
                Pos2::new(bar_rect.right() - 58.0, bar_rect.center().y),
                10.5,
                time,
            );
            let stop_rect = Rect::from_center_size(
                Pos2::new(bar_rect.right() - 23.0, bar_rect.center().y),
                vec2(30.0, 30.0),
            );
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(stop_rect));
            if stop_square_button(&mut child, t("Stop (Esc)", "Stopp (Esc)")).clicked() {
                self.runtime.cancel_flag.store(true, Ordering::SeqCst);
                let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
            }
            if self.view != ActiveView::Approval {
                self.draw_write_line(ui);
            }
            return;
        }

        // Idle / Typing / Reply / SettingsRoot: borderless flat input + optional Sliders/× circle + Sea-blue Mic circle
        let show_aux = sheet_open || self.bar_hovered || !self.prompt_input.is_empty();
        let right_pad = if show_aux { 82.0 } else { 46.0 };

        let input_rect = Rect::from_min_max(
            Pos2::new(bar_rect.left() + 44.0, bar_rect.top() + 9.0),
            Pos2::new(bar_rect.right() - right_pad, bar_rect.bottom() - 9.0),
        );
        let hint = if self.numbers_count > 0 {
            t("Say or type “click 1”...", "Säg eller skriv ”klicka 1”...")
        } else if sheet_open && self.view == ActiveView::Reply {
            t("Ask a follow-up...", "Ställ en följdfråga...")
        } else {
            t("Ask Glide...", "Fråga Glide...")
        };

        let mut input_ui = ui.new_child(egui::UiBuilder::new().max_rect(input_rect));
        let te = egui::TextEdit::singleline(&mut self.prompt_input)
            .frame(false)
            .font(font_regular(14.5))
            .text_color(TEXT)
            .hint_text(egui::RichText::new(hint).color(TEXT_3).font(font_regular(14.5)))
            .desired_width(input_rect.width());
        let resp = input_ui.add(te);
        if self.focus_prompt {
            resp.request_focus();
            self.focus_prompt = false;
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.submit_prompt();
            self.focus_prompt = true;
        }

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
                    self.view = ActiveView::Bar;
                    self.focus_prompt = true;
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

    /// A line to change or add something while Glide works.
    fn draw_write_line(&mut self, ui: &mut egui::Ui) {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), WRITE_H), Sense::hover());
        let well = Rect::from_min_max(
            Pos2::new(row.left() + 14.0, row.top()),
            Pos2::new(row.right() - 14.0, row.bottom() - 10.0),
        );
        ui.painter().rect_filled(well, CornerRadius::same(RADIUS_TILE), WELL);
        let mut line = ui.new_child(egui::UiBuilder::new().max_rect(well.shrink2(vec2(10.0, 7.0))));
        let hint = t("Add or change something...", "Lägg till eller ändra något...");
        let resp = line.add(
            egui::TextEdit::singleline(&mut self.prompt_input)
                .frame(false)
                .font(font_regular(14.0))
                .text_color(TEXT)
                .hint_text(egui::RichText::new(hint).color(TEXT_3).font(font_regular(14.0)))
                .desired_width(well.width() - 20.0),
        );
        if resp.clicked() {
            self.field_clicked = Some(Instant::now());
        }
        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.submit_prompt();
            self.focus_prompt = true;
        }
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
        let Some(ref pending) = self.pending_approval else {
            self.view = ActiveView::Bar;
            return;
        };

        let elapsed = pending.shown_at.elapsed();
        let remaining = (APPROVAL_TIMEOUT_SECS - elapsed.as_secs_f32()).max(0.0);
        if remaining <= 0.0 {
            self.resolve_approval(false);
            return;
        }
        let settled = elapsed >= Duration::from_millis(APPROVAL_SETTLE_MS);
        let read = pending.read;
        // Someone pressed Stop in the meantime.
        if pending.prompt.reply.is_closed() {
            self.resolve_approval(false);
            return;
        }

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.resolve_approval(false);
            return;
        }
        if settled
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
                ui.label(
                    egui::RichText::new(tf!(
                        "{} Denies automatically in {:.0}s.", "{} Blir ett nej om {:.0} s.",
                        if read { t("Click Allow to continue.", "Klicka på Tillåt för att fortsätta.") } else { t("Scroll to the end first.", "Bläddra till slutet först.") },
                        remaining.ceil()
                    ))
                    .color(TEXT_2)
                    .font(font_regular(13.0)),
                );
            });

        if let Some(p) = self.pending_approval.as_mut() {
            p.read |= at_end;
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
            self.view = ActiveView::Bar;
            self.focus_prompt = true;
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

        let ai_sub = format!("{}, {}", self.cfg.provider.label(), self.cfg.model);
        if settings_nav_row(ui, t("Your AI", "Din AI"), Some(&ai_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.draft_key_input.clear();
            self.verify_status = None;
            self.view = ActiveView::SettingsAi;
        }

        let voice_sub = match self.cfg.speech_mode {
            SpeechMode::LocalWhisper => {
                let label = crate::config::find_whisper_spec(&self.cfg.whisper_model)
                    .map(|s| s.label)
                    .unwrap_or("Base (q5_1)");
                tf!("Local Whisper · {label}", "Lokal Whisper · {label}")
            }
            SpeechMode::GeminiStt => t("Gemini STT (cloud speech-to-text)", "Gemini STT (tal till text i molnet)").to_string(),
            SpeechMode::GeminiLive => t("Gemini Live (voice & live screen)", "Gemini Live (röst och skärm direkt)").to_string(),
        };
        if settings_nav_row(ui, t("Voice", "Röst"), Some(&voice_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.draft_gemini_key_input.clear();
            self.gemini_voice_key_msg = None;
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

        let scr_sub = tf!(
            "Screen {} of {}", "Skärm {} av {}",
            self.selected_screen + 1,
            self.monitors.len().max(1)
        );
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
        match self
            .draft_cfg
            .set_api_key(self.draft_cfg.provider, &self.draft_key_input)
        {
            Ok(()) => {
                self.draft_key_input.clear();
                true
            }
            Err(e) => {
                self.verify_status = Some(Err(e));
                false
            }
        }
    }

    fn key_status_color(&self, provider: Provider) -> Color32 {
        if self.draft_cfg.has_key_for(provider) {
            OK
        } else {
            WARN
        }
    }

    fn open_external_link(&mut self, url: &str, for_voice: bool) {
        if let Err(e) = glide_core::system::open_https_url(url) {
            if for_voice {
                self.gemini_voice_key_msg = Some(Err(e.to_string()));
            } else {
                self.verify_status = Some(Err(e.to_string()));
            }
        }
    }

    fn draw_api_key_overview_card(&mut self, ui: &mut egui::Ui) {
        let main_p = self.draft_cfg.provider;
        let main_env = main_p.env_key_name();
        let main_status = self.draft_cfg.api_key_status(main_p);
        let gemini_status = self.draft_cfg.api_key_status(Provider::Gemini);
        let voice_note = match self.draft_cfg.speech_mode {
            SpeechMode::LocalWhisper => {
                t("Only needed if Voice is set to Gemini STT or Live.", "Behövs bara om Röst är inställd på Gemini STT eller Live.")
            }
            SpeechMode::GeminiStt => t("Active now for Gemini STT (cloud transcription).", "Används nu för Gemini STT (tal till text i molnet)."),
            SpeechMode::GeminiLive => t("Active now for Gemini Live (voice & live screen).", "Används nu för Gemini Live (röst och skärm direkt)."),
        };
        let mut clicked_url: Option<&'static str> = None;

        egui::Frame::new()
            .fill(SURFACE_CARD)
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(CornerRadius::same(RADIUS_CARD))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(t("API keys — what each key is for", "API-nycklar – vad de används till"))
                        .color(TEXT)
                        .font(font_semibold(13.5)),
                );
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(t("Main AI (screen & actions)", "Huvud-AI (skärm och handlingar)"))
                            .color(TEXT)
                            .font(font_semibold(13.0)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(&main_status)
                                .color(self.key_status_color(main_p))
                                .font(font_regular(13.0)),
                        );
                    });
                });
                ui.label(
                    egui::RichText::new(tf!(
                        "{} · {main_env} — Reads screenshots & chooses actions.", "{} · {main_env} – Läser skärmbilder och väljer vad som ska göras.",
                        main_p.label()
                    ))
                    .color(TEXT_3)
                    .font(font_regular(13.0)),
                );
                let (url, name) = main_p.api_key_url();
                ui.add_space(2.0);
                if link_button(ui, &tf!("Get key on {name}", "Hämta nyckel hos {name}"), url).clicked() {
                    clicked_url = Some(url);
                }

                ui.add_space(6.0);
                let div_y = ui.cursor().top();
                ui.painter().line_segment(
                    [
                        Pos2::new(ui.min_rect().left(), div_y),
                        Pos2::new(ui.min_rect().right(), div_y),
                    ],
                    Stroke::new(1.0_f32, LINE),
                );
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(t("Voice / Speech (Gemini)", "Röst och tal (Gemini)"))
                            .color(TEXT)
                            .font(font_semibold(13.0)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(&gemini_status)
                                .color(self.key_status_color(Provider::Gemini))
                                .font(font_regular(13.0)),
                        );
                    });
                });
                ui.label(
                    egui::RichText::new(tf!(
                        "Google Gemini · GEMINI_API_KEY — {voice_note}", "Google Gemini · GEMINI_API_KEY – {voice_note}"
                    ))
                    .color(TEXT_3)
                    .font(font_regular(13.0)),
                );
                let (url, name) = Provider::Gemini.api_key_url();
                ui.add_space(2.0);
                if link_button(ui, &tf!("Get key on {name}", "Hämta nyckel hos {name}"), url).clicked() {
                    clicked_url = Some(url);
                }
            });

        if let Some(url) = clicked_url {
            self.open_external_link(url, false);
        }
    }

    fn draw_gemini_voice_key_card(&mut self, ui: &mut egui::Ui) {
        let status = self.draft_cfg.api_key_status(Provider::Gemini);
        let has_key = self.draft_cfg.has_key_for(Provider::Gemini);
        let main_p = self.draft_cfg.provider;
        let mut open_url: Option<&'static str> = None;

        egui::Frame::new()
            .fill(SURFACE_CARD)
            .stroke(Stroke::new(
                1.0_f32,
                if has_key { LINE } else { WARN },
            ))
            .corner_radius(CornerRadius::same(RADIUS_CARD))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(t("Gemini Voice API key", "API-nyckel för Gemini-röst"))
                            .color(TEXT)
                            .font(font_semibold(13.5)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(&status)
                                .color(self.key_status_color(Provider::Gemini))
                                .font(font_regular(13.0)),
                        );
                    });
                });
                ui.add_space(4.0);
                let note = if main_p == Provider::Gemini {
                    t("Uses GEMINI_API_KEY — shared with Google Gemini in Your AI.", "Använder GEMINI_API_KEY, samma som Google Gemini under Din AI.")
                        .to_string()
                } else {
                    tf!(
                        "Uses GEMINI_API_KEY for Voice only (shared with Google Gemini in Your AI). Your main AI stays {}.", "Använder GEMINI_API_KEY bara för rösten (samma som Google Gemini under Din AI). Din huvud-AI är fortfarande {}.",
                        main_p.label()
                    )
                };
                ui.label(
                    egui::RichText::new(note)
                        .color(TEXT_3)
                        .font(font_regular(13.0)),
                );
                let (url, name) = Provider::Gemini.api_key_url();
                ui.add_space(4.0);
                if link_button(ui, &tf!("Get Gemini API key on {name}", "Hämta Gemini-nyckel hos {name}"), url).clicked() {
                    open_url = Some(url);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let input_w = (ui.available_width() - 92.0).max(140.0);
                    egui::Frame::new()
                        .fill(WELL)
                        .corner_radius(CornerRadius::same(RADIUS_TILE))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.draft_gemini_key_input)
                                    .frame(false)
                                    .password(true)
                                    .font(font_mono(13.0))
                                    .hint_text(if has_key {
                                        t("Saved — paste to replace", "Sparad – klistra in ny")
                                    } else {
                                        t("Paste GEMINI_API_KEY...", "Klistra in GEMINI_API_KEY...")
                                    })
                                    .desired_width(input_w - 20.0),
                            );
                        });
                    ui.add_space(8.0);
                    let can_save = !self.draft_gemini_key_input.trim().is_empty();
                    if primary_button(ui, t("Save key", "Spara"), vec2(84.0, 34.0), can_save).clicked() {
                        match self
                            .draft_cfg
                            .set_api_key(Provider::Gemini, &self.draft_gemini_key_input)
                        {
                            Ok(()) => {
                                self.draft_gemini_key_input.clear();
                                self.save_config_now();
                                self.gemini_voice_key_msg =
                                    Some(Ok(t("Gemini Voice key saved (encrypted).", "Nyckeln för Gemini-röst är sparad (krypterad).").to_string()));
                            }
                            Err(e) => {
                                self.gemini_voice_key_msg = Some(Err(e));
                            }
                        }
                    }
                });
                if let Some(ref msg) = self.gemini_voice_key_msg {
                    ui.add_space(6.0);
                    match msg {
                        Ok(t) => {
                            ui.label(
                                egui::RichText::new(t).color(OK).font(font_regular(13.0)),
                            );
                        }
                        Err(e) => {
                            ui.label(
                                egui::RichText::new(e).color(STOP).font(font_regular(13.0)),
                            );
                        }
                    }
                }
            });
        if let Some(url) = open_url {
            self.open_external_link(url, true);
        }
    }

    /// Every model from the provider that works in Glide, after a button press.
    fn draw_all_models(&mut self, ui: &mut egui::Ui) {
        let provider = self.draft_cfg.provider;
        ui.add_space(8.0);
        let list = match &self.all_models {
            Some((shown, list)) if *shown == provider => list,
            _ => {
                if quiet_button(ui, t("Show all models", "Visa alla modeller"), vec2(150.0, 32.0)).clicked() {
                    let mut cfg = self.draft_cfg.clone();
                    let key = self.draft_key_input.trim();
                    let set = if key.is_empty() { Ok(()) } else { cfg.set_api_key(provider, key) };
                    let list = match set {
                        Ok(()) => {
                            let _ = self.runtime.cmd_tx.send(AppCommand::ListModels(cfg));
                            ModelList::Loading
                        }
                        Err(e) => ModelList::Failed(e),
                    };
                    self.model_search.clear();
                    self.all_models = Some((provider, list));
                }
                return;
            }
        };
        let models = match list {
            ModelList::Loading => {
                ui.label(
                    egui::RichText::new(tf!("Getting the list from {}…", "Hämtar listan från {}…", provider.label()))
                        .color(TEXT_3)
                        .font(font_regular(13.0)),
                );
                return;
            }
            ModelList::Failed(e) => {
                ui.label(egui::RichText::new(e).color(STOP).font(font_regular(13.0)));
                ui.add_space(4.0);
                if quiet_button(ui, t("Try again", "Försök igen"), vec2(110.0, 32.0)).clicked() {
                    self.all_models = None;
                }
                return;
            }
            ModelList::Ready(models) => models,
        };

        egui::Frame::new()
            .fill(WELL)
            .corner_radius(CornerRadius::same(RADIUS_TILE))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.model_search)
                        .frame(false)
                        .font(font_regular(13.5))
                        .hint_text(tf!("Search {} models that work in Glide", "Sök bland {} modeller som fungerar i Glide", models.len()))
                        .desired_width(f32::INFINITY),
                );
            });
        ui.add_space(4.0);
        let query = self.model_search.trim().to_lowercase();
        let found: Vec<_> = models
            .iter()
            .filter(|id| query.split_whitespace().all(|w| id.to_lowercase().contains(w)))
            .collect();
        if found.is_empty() {
            ui.label(
                egui::RichText::new(t("Nothing found. Try another name.", "Inget hittades. Prova ett annat namn."))
                    .color(TEXT_3)
                    .font(font_regular(13.0)),
            );
            return;
        }
        let mut picked = None;
        egui::ScrollArea::vertical()
            .id_salt("all_models")
            .max_height(220.0)
            .auto_shrink([false, true])
            .show_rows(ui, 24.0, found.len(), |ui, rows| {
                for id in &found[rows] {
                    ui.horizontal(|ui| {
                        ui.set_height(24.0);
                        let on = self.draft_cfg.model.trim() == id.as_str();
                        let text = egui::RichText::new(id.as_str()).font(font_mono(13.0));
                        let row = egui::Button::new(text).selected(on).frame(on).truncate();
                        if ui.add(row).on_hover_text(id.as_str()).clicked() {
                            picked = Some(id.to_string());
                        }
                    });
                }
            });
        if let Some(id) = picked {
            self.draft_cfg.model = id;
            self.verify_status = None;
        }
    }

    fn draw_settings_ai(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut ai_clicked_url: Option<&'static str> = None;
        self.draw_subpage_header(ui, ctx, t("Your AI", "Din AI"));
        let scroll_h = (ui.available_height() - 62.0).max(160.0);
        egui::ScrollArea::vertical()
            .max_height(scroll_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        self.draw_api_key_overview_card(ui);
                        ui.add_space(12.0);

                        ui.label(
                            egui::RichText::new(t("Main AI provider", "Leverantör för huvud-AI"))
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                        ui.add_space(4.0);
                        egui::ComboBox::from_id_salt("ai_provider")
                            .selected_text(self.draft_cfg.provider.label())
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for p in Provider::ALL {
                                    if ui
                                        .selectable_value(
                                            &mut self.draft_cfg.provider,
                                            p,
                                            p.label(),
                                        )
                                        .changed()
                                    {
                                        self.draft_cfg.model = p.default_model().to_string();
                                        self.verify_status = None;
                                    }
                                }
                            });

                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new(t("Model", "Modell"))
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                        ui.add_space(4.0);
                        let provider = self.draft_cfg.provider;
                        let choices = models::choices(provider);
                        egui::ComboBox::from_id_salt("ai_model")
                            .selected_text(&self.draft_cfg.model)
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for c in choices {
                                    if ui
                                        .selectable_value(
                                            &mut self.draft_cfg.model,
                                            c.id.to_string(),
                                            c.id,
                                        )
                                        .changed()
                                    {
                                        self.verify_status = None;
                                    }
                                }
                            });
                        ui.add_space(6.0);
                        egui::Frame::new()
                            .fill(WELL)
                            .corner_radius(CornerRadius::same(RADIUS_TILE))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.draft_cfg.model)
                                        .frame(false)
                                        .font(font_mono(13.5))
                                        .hint_text(t("Or type another model", "Eller skriv en annan modell"))
                                        .desired_width(f32::INFINITY),
                                );
                            });
                        let note = models::note(provider, &self.draft_cfg.model);
                        if !note.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(note)
                                    .color(TEXT_3)
                                    .font(font_regular(13.0)),
                            );
                        }
                        self.draw_all_models(ui);

                        ui.add_space(10.0);
                        let has = self.draft_cfg.has_key_for(self.draft_cfg.provider);
                        let env_name = provider.env_key_name();
                        ui.label(
                            egui::RichText::new(tf!(
                                "{} API key ({env_name}) — for main AI", "API-nyckel för {} ({env_name}) – till huvud-AI",
                                self.draft_cfg.provider.label()
                            ))
                            .color(TEXT_2)
                            .font(font_regular(13.0)),
                        );
                        ui.add_space(4.0);
                        egui::Frame::new()
                            .fill(WELL)
                            .corner_radius(CornerRadius::same(RADIUS_TILE))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.draft_key_input)
                                        .frame(false)
                                        .password(true)
                                        .font(font_mono(13.5))
                                        .hint_text(if has {
                                            t("Saved (encrypted) — paste to replace", "Sparad (krypterad) – klistra in för att byta")
                                        } else {
                                            t("Paste API key...", "Klistra in API-nyckel...")
                                        })
                                        .desired_width(f32::INFINITY),
                                );
                            });
                        ui.add_space(4.0);
                        let purpose_hint = if self.draft_cfg.provider == Provider::Gemini {
                            t("Reads screenshots & runs actions. Also used for Gemini STT and Gemini Live in Voice.", "Läser skärmbilder och utför saker. Används också för Gemini STT och Gemini Live under Röst.")
                        } else {
                            t("Reads screenshots & runs actions. Gemini Voice uses GEMINI_API_KEY in Settings → Voice.", "Läser skärmbilder och utför saker. Gemini-rösten använder GEMINI_API_KEY i Inställningar → Röst.")
                        };
                        ui.label(
                            egui::RichText::new(purpose_hint)
                                .color(TEXT_3)
                                .font(font_regular(13.0)),
                        );
                        let (url, name) = provider.api_key_url();
                        ui.add_space(4.0);
                        if link_button(ui, &tf!("Get {name} API key", "Hämta API-nyckel hos {name}"), url).clicked() {
                            ai_clicked_url = Some(url);
                        }

                        if let Some(ref res) = self.verify_status {
                            ui.add_space(8.0);
                            match res {
                                Ok(msg) => {
                                    ui.label(
                                        egui::RichText::new(msg).color(OK).font(font_regular(13.5)),
                                    );
                                }
                                Err(err) => {
                                    ui.label(
                                        egui::RichText::new(err)
                                            .color(STOP)
                                            .font(font_regular(13.5)),
                                    );
                                }
                            }
                        }
                    });
            });

        let bar_y = ui.cursor().top();
        ui.painter().line_segment(
            [Pos2::new(16.0, bar_y), Pos2::new(BAR_SHEET_W - 16.0, bar_y)],
            Stroke::new(1.0_f32, LINE),
        );
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if quiet_button(ui, t("Test", "Testa"), vec2(90.0, 36.0)).clicked() {
                        let mut test_cfg = self.draft_cfg.clone();
                        let set = if self.draft_key_input.trim().is_empty() {
                            Ok(())
                        } else {
                            test_cfg.set_api_key(test_cfg.provider, &self.draft_key_input)
                        };
                        match set {
                            Ok(()) => {
                                self.verify_status =
                                    Some(Ok(tf!("Testing {}…", "Testar {}…", test_cfg.model.trim())));
                                let _ =
                                    self.runtime.cmd_tx.send(AppCommand::VerifyConfig(test_cfg));
                            }
                            Err(e) => self.verify_status = Some(Err(e)),
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if primary_button(ui, t("Save", "Spara"), vec2(110.0, 36.0), true).clicked()
                            && self.keep_typed_key()
                        {
                            // AI-6: switching AI resets t("Never", "Aldrig") back to t("Only when it matters", "Bara när det spelar roll")
                            // and turns off t("Share button names", "Dela knappnamn").
                            if self.draft_cfg.provider != self.cfg.provider {
                                if self.draft_cfg.review == ReviewMode::Never {
                                    self.draft_cfg.review = ReviewMode::Matters;
                                }
                                self.draft_cfg.share_controls = false;
                            }
                            self.draft_cfg.setup_done = true;
                            self.draft_cfg.old_ai = None;
                            self.save_config_now();
                            self.view = ActiveView::SettingsRoot;
                        }
                    });
                });
            });
        if let Some(url) = ai_clicked_url {
            self.open_external_link(url, false);
        }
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

                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(t("Speech engine", "Talmotor"))
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                    });

                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(8, 0))
                    .show(ui, |ui| {
                        if radio_choice_row(
                            ui,
                            self.draft_cfg.speech_mode == SpeechMode::LocalWhisper,
                            t("Local Whisper", "Lokal Whisper"),
                            t("Your voice never leaves your PC", "Rösten lämnar aldrig datorn"),
                            Some("Offline"),
                        )
                        .clicked()
                        {
                            self.draft_cfg.speech_mode = SpeechMode::LocalWhisper;
                            self.save_config_now();
                        }
                        if radio_choice_row(
                            ui,
                            self.draft_cfg.speech_mode == SpeechMode::GeminiStt,
                            "Gemini STT",
                            t("Google turns your voice into text", "Google gör rösten till text"),
                            Some(t("Cloud", "Moln")),
                        )
                        .clicked()
                        {
                            self.draft_cfg.speech_mode = SpeechMode::GeminiStt;
                            self.gemini_voice_key_msg = None;
                            self.save_config_now();
                        }
                        if radio_choice_row(
                            ui,
                            self.draft_cfg.speech_mode == SpeechMode::GeminiLive,
                            "Gemini Live",
                            t("Google hears and sees you live", "Google hör dig och ser skärmen direkt"),
                            Some("Live"),
                        )
                        .clicked()
                        {
                            self.draft_cfg.speech_mode = SpeechMode::GeminiLive;
                            self.gemini_voice_key_msg = None;
                            self.save_config_now();
                        }
                    });

                match self.draft_cfg.speech_mode {
                    SpeechMode::LocalWhisper => {
                        let mut act_early = self.draft_cfg.act_while_speaking;
                        if settings_toggle_row(
                            ui,
                            t("Act while speaking", "Agera medan du pratar"),
                            Some(t("Start with the first step, such as opening an app", "Börja med första steget, som att öppna ett program")),
                            &mut act_early,
                        ) {
                            self.draft_cfg.act_while_speaking = act_early;
                            self.save_config_now();
                        }

                        // Local Whisper model selector with exact download sizes
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(16, 10))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(t("Speech model (local Whisper)", "Talmodell (lokal Whisper)"))
                                        .color(TEXT_2)
                                        .font(font_regular(13.0)),
                                );
                                ui.add_space(6.0);

                                for spec in crate::config::WHISPER_MODELS {
                                    let installed =
                                        AppConfig::is_whisper_model_downloaded(spec.id);
                                    let selected = self.draft_cfg.whisper_model == spec.id
                                        && (installed || spec.bundled);
                                    let dl_state = self
                                        .whisper_dl
                                        .as_ref()
                                        .filter(|(id, _, _)| id == spec.id)
                                        .map(|(_, d, t)| (*d, *t));

                                    egui::Frame::new()
                                        .fill(if selected { SURFACE_CARD } else { WELL })
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            if selected { PRIMARY } else { LINE },
                                        ))
                                        .corner_radius(CornerRadius::same(RADIUS_TILE))
                                        .inner_margin(egui::Margin::symmetric(10, 8))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.set_max_width(215.0);
                                                    let title = format!(
                                                        "{} · {}",
                                                        spec.label, spec.size_label
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(title)
                                                            .color(TEXT)
                                                            .font(font_semibold(13.5)),
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(t(spec.detail.0, spec.detail.1))
                                                            .color(TEXT_3)
                                                            .font(font_regular(13.0)),
                                                    );
                                                });
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if let Some((done, total)) = dl_state {
                                                            if quiet_button(
                                                                ui,
                                                                t("Cancel", "Avbryt"),
                                                                vec2(72.0, 28.0),
                                                            )
                                                            .clicked()
                                                            {
                                                                let _ = self.runtime.cmd_tx.send(
                                                                    AppCommand::CancelWhisperDownload,
                                                                );
                                                            }
                                                            let pct = if total > 0 {
                                                                (done as f32 / total as f32) * 100.0
                                                            } else {
                                                                0.0
                                                            };
                                                            ui.label(
                                                                egui::RichText::new(format!(
                                                                    "{pct:.0}%"
                                                                ))
                                                                .color(PRIMARY)
                                                                .font(font_mono(13.0)),
                                                            );
                                                        } else if installed {
                                                            if selected {
                                                                ui.label(
                                                                    egui::RichText::new(t("In use", "Används"))
                                                                        .color(OK)
                                                                        .font(font_semibold(13.0)),
                                                                );
                                                            } else if primary_button(
                                                                ui,
                                                                t("Use", "Använd"),
                                                                vec2(64.0, 28.0),
                                                                true,
                                                            )
                                                            .clicked()
                                                            {
                                                                self.draft_cfg.whisper_model =
                                                                    spec.id.to_string();
                                                                self.save_config_now();
                                                            }
                                                            if !spec.bundled
                                                                && quiet_button(
                                                                    ui,
                                                                    t("Delete", "Ta bort"),
                                                                    vec2(64.0, 28.0),
                                                                )
                                                                .clicked()
                                                            {
                                                                let _ = self.runtime.cmd_tx.send(
                                                                    AppCommand::DeleteWhisperModel(
                                                                        spec.id.to_string(),
                                                                    ),
                                                                );
                                                            }
                                                        } else if quiet_button(
                                                            ui,
                                                            t("Download", "Ladda ner"),
                                                            vec2(88.0, 28.0),
                                                        )
                                                        .clicked()
                                                        {
                                                            self.whisper_dl = Some((
                                                                spec.id.to_string(),
                                                                0,
                                                                spec.expected_bytes,
                                                            ));
                                                            self.whisper_dl_msg = None;
                                                            let _ = self.runtime.cmd_tx.send(
                                                                AppCommand::DownloadWhisperModel(
                                                                    spec.id.to_string(),
                                                                ),
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                            if let Some((done, total)) = dl_state {
                                                let frac = if total > 0 {
                                                    (done as f32 / total as f32).clamp(0.0, 1.0)
                                                } else {
                                                    0.0
                                                };
                                                ui.add_space(6.0);
                                                ui.add(
                                                    egui::ProgressBar::new(frac)
                                                        .desired_height(6.0)
                                                        .fill(PRIMARY),
                                                );
                                                let done_mb = done as f64 / 1_048_576.0;
                                                let tot_mb = total as f64 / 1_048_576.0;
                                                ui.label(
                                                    egui::RichText::new(tf!(
                                                        "{done_mb:.0} / {tot_mb:.0} MB downloaded", "{done_mb:.0} / {tot_mb:.0} MB hämtat"
                                                    ))
                                                    .color(TEXT_3)
                                                    .font(font_mono(13.0)),
                                                );
                                            }
                                        });
                                    ui.add_space(6.0);
                                }

                                if let Some(ref msg) = self.whisper_dl_msg {
                                    match msg {
                                        Ok(t) => {
                                            ui.label(
                                                egui::RichText::new(t)
                                                    .color(OK)
                                                    .font(font_regular(13.0)),
                                            );
                                        }
                                        Err(e) => {
                                            ui.label(
                                                egui::RichText::new(e)
                                                    .color(STOP)
                                                    .font(font_regular(13.0)),
                                            );
                                        }
                                    }
                                }
                            });
                    }
                    SpeechMode::GeminiStt => {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(16, 10))
                            .show(ui, |ui| {
                                self.draw_gemini_voice_key_card(ui);
                                ui.add_space(10.0);

                                ui.label(
                                    egui::RichText::new(t("Transcription model", "Modell för tal till text"))
                                        .color(TEXT_2)
                                        .font(font_regular(13.0)),
                                );
                                ui.add_space(4.0);
                                egui::ComboBox::from_id_salt("gemini_stt_model_preset")
                                    .selected_text(&self.draft_cfg.gemini_stt_model)
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        for m in GEMINI_STT_MODELS {
                                            if ui
                                                .selectable_value(
                                                    &mut self.draft_cfg.gemini_stt_model,
                                                    m.to_string(),
                                                    m,
                                                )
                                                .changed()
                                            {
                                                self.save_config_now();
                                            }
                                        }
                                    });
                                ui.add_space(6.0);
                                egui::Frame::new()
                                    .fill(WELL)
                                    .corner_radius(CornerRadius::same(RADIUS_TILE))
                                    .inner_margin(egui::Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(
                                                    &mut self.draft_cfg.gemini_stt_model,
                                                )
                                                .frame(false)
                                                .font(font_mono(13.0))
                                                .hint_text(t("Custom Gemini model id", "Egen Gemini-modell"))
                                                .desired_width(f32::INFINITY),
                                            )
                                            .lost_focus()
                                        {
                                            self.save_config_now();
                                        }
                                    });
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        t("Only your finished voice clip is sent to Google Gemini for text transcription. Screenshots are only sent to your main AI.", "Bara ditt färdiga ljudklipp skickas till Google Gemini för att bli text. Skärmbilder skickas bara till din huvud-AI."),
                                    )
                                    .color(TEXT_3)
                                    .font(font_regular(13.0)),
                                );
                            });
                    }
                    SpeechMode::GeminiLive => {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(16, 10))
                            .show(ui, |ui| {
                                self.draw_gemini_voice_key_card(ui);
                                ui.add_space(10.0);

                                ui.label(
                                    egui::RichText::new(t("Live model", "Live-modell"))
                                        .color(TEXT_2)
                                        .font(font_regular(13.0)),
                                );
                                ui.add_space(4.0);
                                egui::ComboBox::from_id_salt("gemini_live_model_preset")
                                    .selected_text(&self.draft_cfg.gemini_live_model)
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        for m in GEMINI_LIVE_MODELS {
                                            if ui
                                                .selectable_value(
                                                    &mut self.draft_cfg.gemini_live_model,
                                                    m.to_string(),
                                                    m,
                                                )
                                                .changed()
                                            {
                                                self.save_config_now();
                                            }
                                        }
                                    });
                                ui.add_space(6.0);
                                egui::Frame::new()
                                    .fill(WELL)
                                    .corner_radius(CornerRadius::same(RADIUS_TILE))
                                    .inner_margin(egui::Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(
                                                    &mut self.draft_cfg.gemini_live_model,
                                                )
                                                .frame(false)
                                                .font(font_mono(13.0))
                                                .hint_text(t("Custom Gemini Live model id", "Egen Gemini Live-modell"))
                                                .desired_width(f32::INFINITY),
                                            )
                                            .lost_focus()
                                        {
                                            self.save_config_now();
                                        }
                                    });
                                let note = config::gemini_live_model_note(
                                    self.draft_cfg.gemini_live_model.trim(),
                                );
                                if !note.is_empty() {
                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new(note)
                                            .color(TEXT_3)
                                            .font(font_regular(13.0)),
                                    );
                                }

                                ui.add_space(10.0);
                                ui.label(
                                    egui::RichText::new(t("Voice", "Röst"))
                                        .color(TEXT_2)
                                        .font(font_regular(13.0)),
                                );
                                ui.add_space(4.0);
                                egui::ComboBox::from_id_salt("gemini_live_voice_combo")
                                    .selected_text(&self.draft_cfg.gemini_live_voice)
                                    .width(ui.available_width())
                                    .show_ui(ui, |ui| {
                                        for v in GEMINI_LIVE_VOICES {
                                            if ui
                                                .selectable_value(
                                                    &mut self.draft_cfg.gemini_live_voice,
                                                    v.to_string(),
                                                    v,
                                                )
                                                .changed()
                                            {
                                                self.save_config_now();
                                            }
                                        }
                                    });
                            });

                        if !live_duplex::is_duplex(&self.draft_cfg.gemini_live_model) {
                            let mut act_early = self.draft_cfg.act_while_speaking;
                            if settings_toggle_row(
                                ui,
                                t("Act while speaking", "Agera medan du pratar"),
                                Some(t("Open an app before you finish the sentence", "Öppna ett program innan du har pratat klart")),
                                &mut act_early,
                            ) {
                                self.draft_cfg.act_while_speaking = act_early;
                                self.save_config_now();
                            }
                        }

                        let reply_idx = if self.draft_cfg.gemini_live_reply_audio {
                            0
                        } else {
                            1
                        };
                        if let Some(pick) = segmented_row(
                            ui,
                            t("Reply mode", "Svarar med"),
                            &[t("Voice & text", "Röst och text"), t("Text only", "Bara text")],
                            reply_idx,
                        ) {
                            self.draft_cfg.gemini_live_reply_audio = pick == 0;
                            self.save_config_now();
                        }

                        let fps_idx = match self.draft_cfg.live_video_fps {
                            1 => 0,
                            2 => 1,
                            _ => 2,
                        };
                        if let Some(pick) = segmented_row(
                            ui,
                            t("Live video speed", "Bilder av skärmen"),
                            &[t("1 fps", "1/s"), t("2 fps", "2/s"), t("4 fps", "4/s")],
                            fps_idx,
                        ) {
                            self.draft_cfg.live_video_fps = match pick {
                                0 => 1,
                                1 => 2,
                                _ => 4,
                            };
                            self.save_config_now();
                        }

                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(16, 8))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(
                                        t("Streams mic audio and screen frames to Google Gemini Live. Live transcripts show what it heard and said.", "Skickar ljud och skärmbilder löpande till Google Gemini Live. Texten visar vad den hörde och sa."),
                                    )
                                    .color(TEXT_3)
                                    .font(font_regular(13.0)),
                                );
                            });
                    }
                }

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

    fn draw_settings_screen(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("Screen", "Skärm"));
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                let mons = self.monitors.clone();
                for (i, m) in mons.iter().enumerate() {
                    let title = if m.primary {
                        tf!("Screen {} (Main)", "Skärm {} (huvudskärm)", i + 1)
                    } else {
                        tf!("Screen {}", "Skärm {}", i + 1)
                    };
                    let sub = format!("{} × {}", m.width, m.height);
                    if radio_choice_row(ui, self.selected_screen == i, &title, &sub, None).clicked()
                    {
                        self.selected_screen = i;
                        self.cfg.screen_index = i;
                        self.draft_cfg.screen_index = i;
                        let _ = self.runtime.cmd_tx.send(AppCommand::SelectScreen(i));
                    }
                }
            });
    }

    fn draw_settings_shortcut(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, t("Shortcut", "Genväg"));
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                for hk in HOTKEY_CHOICES {
                    if radio_choice_row(
                        ui,
                        self.draft_cfg.hotkey == hk,
                        hk,
                        t("Tap to show or hide, hold to talk", "Tryck: visa eller dölj. Håll: prata"),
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

        let mut share_controls = self.draft_cfg.share_controls;
        if settings_toggle_row(
            ui,
            t("Share button names", "Dela knappnamn"),
            Some(t("The AI can click buttons by name", "AI:n kan klicka på knappar med namn")),
            &mut share_controls,
        ) {
            self.draft_cfg.share_controls = share_controls;
            self.save_config_now();
        }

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
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut self.draft_cfg.instructions)
                                .frame(false)
                                .desired_rows(2)
                                .hint_text(t("How Glide should work with you...", "Hur Glide ska arbeta med dig..."))
                                .desired_width(f32::INFINITY),
                        );
                        if resp.lost_focus() {
                            self.save_config_now();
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
            self.focus_prompt = true;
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
            self.view = ActiveView::SetupChooseAi;
        }
    }

    fn draw_setup_choose_ai(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = self.draw_setup_chrome(ui, ctx);
        let tx = full.left() + 48.0;

        ui.painter().text(
            Pos2::new(tx, full.top() + 36.0),
            Align2::LEFT_TOP,
            t("Choose your AI", "Välj din AI"),
            font_semibold(30.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.top() + 78.0),
            Align2::LEFT_TOP,
            match &self.draft_cfg.old_ai {
                Some(old) => tf!("Glide can’t use {old} any more. Your other settings are still here.", "Glide kan inte använda {old} längre. Dina andra inställningar är kvar."),
                None => t("It reads your screen and works out the steps. You can switch any time.", "Den läser din skärm och räknar ut stegen. Du kan byta när du vill.").to_string(),
            },
            font_regular(14.5),
            TEXT_2,
        );

        // 2-column card layout: big featured card on left + 3 stacked cards on right
        let cards_top = full.top() + 118.0;
        let left_card = Rect::from_min_size(Pos2::new(tx, cards_top), vec2(246.0, 236.0));
        let lr = ui.interact(left_card, ui.id().with("card_openrouter"), Sense::click());
        let l_bg = if lr.hovered() {
            Color32::from_rgb(26, 94, 114)
        } else {
            DEEP
        };
        ui.painter()
            .rect_filled(left_card, CornerRadius::same(RADIUS_CARD), l_bg);
        ui.painter().rect_stroke(
            left_card,
            CornerRadius::same(RADIUS_CARD),
            Stroke::new(1.5_f32, PRIMARY),
            egui::StrokeKind::Inside,
        );
        // t("Best for most people", "Bäst för de flesta") pill top-right inside card
        let pill = Rect::from_min_size(
            Pos2::new(left_card.right() - 140.0, left_card.top() + 16.0),
            vec2(124.0, 24.0),
        );
        ui.painter()
            .rect_filled(pill, CornerRadius::same(RADIUS_CONTROL), FILL);
        ui.painter().text(
            pill.center(),
            Align2::CENTER_CENTER,
            t("Best for most people", "Bäst för de flesta"),
            font_semibold(12.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(left_card.left() + 18.0, left_card.bottom() - 88.0),
            Align2::LEFT_TOP,
            t("Use OpenRouter", "Använd OpenRouter"),
            font_semibold(21.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(left_card.left() + 18.0, left_card.bottom() - 56.0),
            Align2::LEFT_TOP,
            t("One key for models from OpenAI,\nGoogle, Anthropic and others.", "En nyckel för modeller från OpenAI,\nGoogle, Anthropic och andra."),
            font_regular(13.5),
            TEXT_2,
        );
        if lr.clicked() {
            self.draft_cfg.provider = Provider::OpenRouter;
            self.draft_cfg.model = Provider::OpenRouter.default_model().to_string();
            self.view = ActiveView::SetupKey;
        }

        // Right 3 stacked cards
        let right_x = left_card.right() + 14.0;
        let right_w = full.right() - 48.0 - right_x;
        let choices: [(&str, &str, Provider); 3] = [
            (
                t("Use Google Gemini", "Använd Google Gemini"),
                t("Works with Google’s free plan.", "Fungerar med Googles gratisplan."),
                Provider::Gemini,
            ),
            (
                t("Use OpenAI", "Använd OpenAI"),
                t("GPT models, straight from OpenAI.", "Direkt från OpenAI."),
                Provider::OpenAi,
            ),
            (
                t("Use Claude", "Använd Claude"),
                t("Claude models, straight from Anthropic.", "Direkt från Anthropic."),
                Provider::Claude,
            ),
        ];

        for (i, (title, sub, prov)) in choices.iter().enumerate() {
            let r = Rect::from_min_size(
                Pos2::new(right_x, cards_top + (i as f32) * 80.0),
                vec2(right_w, 72.0),
            );
            let resp = ui.interact(r, ui.id().with(("card_r", i)), Sense::click());
            let bg = if resp.hovered() {
                Color32::from_rgb(22, 66, 80)
            } else {
                SURFACE_CARD
            };
            ui.painter()
                .rect_filled(r, CornerRadius::same(RADIUS_CARD), bg);
            ui.painter().rect_stroke(
                r,
                CornerRadius::same(RADIUS_CARD),
                Stroke::new(1.0_f32, LINE),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                Pos2::new(r.left() + 16.0, r.top() + 14.0),
                Align2::LEFT_TOP,
                *title,
                font_semibold(15.0),
                TEXT,
            );
            ui.painter().text(
                Pos2::new(r.left() + 16.0, r.top() + 38.0),
                Align2::LEFT_TOP,
                *sub,
                font_regular(13.0),
                TEXT_2,
            );
            if resp.clicked() {
                self.draft_cfg.provider = *prov;
                self.draft_cfg.model = prov.default_model().to_string();
                self.view = ActiveView::SetupKey;
            }
        }

        // Bottom-left Back `<` button
        let back_rect = Rect::from_min_size(Pos2::new(tx, full.bottom() - 56.0), vec2(34.0, 34.0));
        let mut back_ui = ui.new_child(egui::UiBuilder::new().max_rect(back_rect));
        if quiet_button(&mut back_ui, "<", vec2(34.0, 34.0)).clicked() {
            self.view = ActiveView::SetupWelcome;
        }
    }

    fn draw_setup_key(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full = self.draw_setup_chrome(ui, ctx);
        let tx = full.left() + 48.0;

        ui.painter().text(
            Pos2::new(tx, full.top() + 36.0),
            Align2::LEFT_TOP,
            t("Paste your API key", "Klistra in din API-nyckel"),
            font_semibold(30.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.top() + 78.0),
            Align2::LEFT_TOP,
            t("You can change your AI or switch models any time in Settings.", "Du kan byta AI eller modell när du vill i Inställningar."),
            font_regular(14.5),
            TEXT_2,
        );

        // Dark card container
        let card = Rect::from_min_size(
            Pos2::new(tx, full.top() + 116.0),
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

        let inner = card.shrink2(vec2(18.0, 16.0));
        let mut inner_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        let mut setup_clicked_url: Option<&'static str> = None;

        // Provider quick-switch pills when using API key
        inner_ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for p in Provider::ALL {
                let sel = self.draft_cfg.provider == p;
                let r = if sel {
                    primary_button(ui, p.label(), vec2(108.0, 28.0), true)
                } else {
                    quiet_button(ui, p.label(), vec2(108.0, 28.0))
                };
                if r.clicked() {
                    self.draft_cfg.provider = p;
                    self.draft_cfg.model = p.default_model().to_string();
                    self.verify_status = None;
                }
            }
        });
        inner_ui.add_space(10.0);
        egui::Frame::new()
            .fill(WELL)
            .corner_radius(CornerRadius::same(RADIUS_TILE))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(&mut inner_ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.draft_key_input)
                        .frame(false)
                        .password(true)
                        .font(font_mono(14.0))
                        .hint_text(t("Paste API key...", "Klistra in API-nyckel..."))
                        .desired_width(f32::INFINITY),
                );
            });
        inner_ui.add_space(8.0);
        inner_ui.label(
            egui::RichText::new(tf!(
                "Encrypted with Windows DPAPI. Only ever sent to {}, never to anyone else.", "Krypteras med Windows DPAPI. Skickas bara till {}, aldrig till någon annan.",
                self.draft_cfg.provider.label()
            ))
            .color(OK)
            .font(font_regular(13.0)),
        );
        let (url, name) = self.draft_cfg.provider.api_key_url();
        inner_ui.add_space(6.0);
        if link_button(&mut inner_ui, &tf!("Get your API key on {name}", "Hämta din API-nyckel hos {name}"), url).clicked() {
            setup_clicked_url = Some(url);
        }

        if let Some(ref res) = self.verify_status {
            inner_ui.add_space(8.0);
            match res {
                Ok(m) => {
                    inner_ui.label(egui::RichText::new(m).color(OK).font(font_regular(13.5)));
                }
                Err(e) => {
                    inner_ui.label(egui::RichText::new(e).color(STOP).font(font_regular(13.5)));
                }
            }
        }

        // Bottom Back `<` + Test + Signal-yellow `Continue`
        let back_rect = Rect::from_min_size(Pos2::new(tx, full.bottom() - 56.0), vec2(34.0, 34.0));
        let mut back_ui = ui.new_child(egui::UiBuilder::new().max_rect(back_rect));
        if quiet_button(&mut back_ui, "<", vec2(34.0, 34.0)).clicked() {
            self.view = ActiveView::SetupChooseAi;
        }

        let cont_rect = Rect::from_min_size(
            Pos2::new(full.right() - 168.0, full.bottom() - 60.0),
            vec2(120.0, 40.0),
        );
        let mut cont_ui = ui.new_child(egui::UiBuilder::new().max_rect(cont_rect));
        if primary_button(&mut cont_ui, t("Continue", "Fortsätt"), vec2(120.0, 40.0), true).clicked()
            && self.keep_typed_key()
        {
            self.draft_cfg.setup_done = true;
            self.draft_cfg.old_ai = None;
            self.save_config_now();
            self.open_mic_test();
        }
        if let Some(url) = setup_clicked_url {
            self.open_external_link(url, false);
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
                "Hold {} and say them, or press the button. No AI needed.",
                "Håll ner {} och säg dem, eller tryck på knappen. Ingen AI behövs.",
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
            self.focus_prompt = true;
        }
    }
}

impl eframe::App for GlideApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // The window has come up since the last frame. Whoever was typing goes on.
        if let Some(hwnd) = self.give_focus_back.take() {
            glide_core::system::focus_window(hwnd);
        }
        self.track_target_window();
        self.drain_events(ctx);
        self.poll_system_events(ctx);
        self.sync_window_geometry(ctx);

        if self.view != ActiveView::Approval && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.is_busy() || self.mic_active || self.numbers_count > 0 {
                self.runtime.cancel_flag.store(true, Ordering::SeqCst);
                let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
                self.mic_test = MicTest::Off;
            } else if !matches!(
                self.view,
                ActiveView::Bar
                    | ActiveView::SetupWelcome
                    | ActiveView::SetupChooseAi
                    | ActiveView::SetupKey
                    | ActiveView::SetupMic
                    | ActiveView::SetupTry
            ) {
                self.view = ActiveView::Bar;
                self.focus_prompt = true;
            }
        }

        if self.wave_mode != WaveMode::Idle
            || self.view == ActiveView::Approval
            || matches!(self.view, ActiveView::SetupWelcome | ActiveView::SetupMic)
        {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint_after(Duration::from_millis(120));
        }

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
                ActiveView::SettingsAi => self.draw_settings_ai(ui, ctx),
                ActiveView::SettingsVoice => self.draw_settings_voice(ui, ctx),
                ActiveView::SettingsAskBefore => self.draw_settings_ask_before(ui, ctx),
                ActiveView::SettingsScreen => self.draw_settings_screen(ui, ctx),
                ActiveView::SettingsShortcut => self.draw_settings_shortcut(ui, ctx),
                ActiveView::SettingsMore => self.draw_settings_more(ui, ctx),
                ActiveView::SetupWelcome => self.draw_setup_welcome(ui, ctx),
                ActiveView::SetupChooseAi => self.draw_setup_choose_ai(ui, ctx),
                ActiveView::SetupKey => self.draw_setup_key(ui, ctx),
                ActiveView::SetupMic => self.draw_setup_mic(ui, ctx),
                ActiveView::SetupTry => self.draw_setup_try(ui, ctx),
            }
        });

        // Glide waits with its own keys and clicks while someone writes here.
        let writing = glide_core::system::active_window() == self.own_hwnd
            && ctx.wants_keyboard_input()
            && (!self.prompt_input.trim().is_empty()
                || self.field_clicked.is_some_and(|at| at.elapsed() < Duration::from_secs(5)));
        self.runtime.person.writing.store(writing, Ordering::SeqCst);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.runtime.cmd_tx.send(AppCommand::Shutdown);
    }
}

/// The page to show with `--preview=<name>`.
fn preview_view(name: &str) -> Option<ActiveView> {
    Some(match name {
        "working" | "drawing" => ActiveView::Bar,
        "unfinished" => ActiveView::Reply,
        "question" => ActiveView::Approval,
        "settings" => ActiveView::SettingsRoot,
        "ai" => ActiveView::SettingsAi,
        "voice" => ActiveView::SettingsVoice,
        "ask" => ActiveView::SettingsAskBefore,
        "screen" => ActiveView::SettingsScreen,
        "shortcut" => ActiveView::SettingsShortcut,
        "more" => ActiveView::SettingsMore,
        "welcome" => ActiveView::SetupWelcome,
        "choose" => ActiveView::SetupChooseAi,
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
                    read: false,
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
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--check" || a == "--smoke") {
        std::process::exit(run_headless_check());
    }
    let allow_capture = args.iter().any(|a| a == "--allow-capture");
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
    mode: BarMode,
    has_input_or_numbers: bool,
    reply_len: usize,
    has_error: bool,
    can_go_on: bool,
) -> egui::Vec2 {
    let write_h = if mode == BarMode::Busy { WRITE_H } else { 0.0 };
    match view {
        ActiveView::SetupWelcome
        | ActiveView::SetupChooseAi
        | ActiveView::SetupKey
        | ActiveView::SetupMic
        | ActiveView::SetupTry => vec2(SETUP_W, SETUP_H),
        ActiveView::Bar => {
            let w = match mode {
                BarMode::Busy => BAR_SHEET_W,
                BarMode::Idle if has_input_or_numbers => BAR_TYPING_W,
                _ => BAR_IDLE_W,
            };
            vec2(w, BAR_H + write_h)
        }
        ActiveView::Reply => {
            let least = if has_error { 0.0 } else { 2.0 };
            let lines = (reply_len as f32 / 46.0).ceil().clamp(least, 12.0);
            let err_h = if has_error { 54.0 } else { 0.0 };
            let go_h = if has_error && can_go_on { 40.0 } else { 0.0 };
            let h = (BAR_H + 30.0 + lines * 20.0 + err_h).clamp(112.0, 320.0) + go_h + write_h;
            vec2(BAR_SHEET_W, h)
        }
        ActiveView::Approval => vec2(BAR_SHEET_W, 214.0),
        ActiveView::SettingsRoot => vec2(BAR_SHEET_W, BAR_H + 362.0 + write_h),
        ActiveView::SettingsAi => vec2(BAR_SHEET_W, 576.0),
        ActiveView::SettingsVoice => vec2(BAR_SHEET_W, 580.0),
        ActiveView::SettingsAskBefore => vec2(BAR_SHEET_W, 386.0),
        ActiveView::SettingsScreen => vec2(BAR_SHEET_W, 240.0),
        ActiveView::SettingsShortcut => vec2(BAR_SHEET_W, 252.0),
        ActiveView::SettingsMore => vec2(BAR_SHEET_W, 536.0),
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
        let bar = |mode, input| compute_window_size(ActiveView::Bar, mode, input, 0, false, false);
        assert_eq!(bar(BarMode::Idle, false), vec2(BAR_IDLE_W, BAR_H));
        // Hover is not even a parameter of compute_window_size, guaranteeing zero hover oscillation.
        assert_eq!(bar(BarMode::Idle, true), vec2(BAR_TYPING_W, BAR_H));
        assert_eq!(bar(BarMode::Listening, false), vec2(BAR_IDLE_W, BAR_H));
        // There is always room to write while Glide works, and writing doesn't move anything.
        assert_eq!(bar(BarMode::Busy, false), vec2(BAR_SHEET_W, BAR_H + WRITE_H));
        assert_eq!(bar(BarMode::Busy, true), bar(BarMode::Busy, false));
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
}
