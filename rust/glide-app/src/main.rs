#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_io;
mod config;
mod executor;
mod live_duplex;
mod models;
mod overlay;
mod providers;
mod servers;
mod theme;

use crate::config::{
    AppConfig, CursorSpeed, Language, OverlayStyle, Provider, ReviewMode, SpeechMode,
    GEMINI_LIVE_MODELS, GEMINI_LIVE_VOICES, GEMINI_STT_MODELS,
};
use crate::executor::{AppCommand, ApprovalPrompt, RuntimeHandle, UiEvent};
use crate::theme::{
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
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const BAR_IDLE_W: f32 = 284.0;
const BAR_TYPING_W: f32 = 368.0;
const BAR_SHEET_W: f32 = 392.0;
const BAR_H: f32 = 46.0;
const SETUP_W: f32 = 600.0;
const SETUP_H: f32 = 436.0;
const APPROVAL_SETTLE_MS: u64 = 400;
const APPROVAL_TIMEOUT_SECS: f32 = 24.0;

const HOTKEY_CHOICES: [&str; 3] = ["Ctrl+Space", "Alt+Space", "Ctrl+Shift+Space"];

/// The full list of a provider's models in Settings → Your AI.
enum ModelList {
    Loading,
    Ready(Vec<models::Listed>),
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
}

struct PendingApproval {
    prompt: ApprovalPrompt,
    shown_at: Instant,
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
    current_size: egui::Vec2,
    _tray: Option<TrayIcon>,
    tray_show_id: Option<MenuId>,
    tray_numbers_id: Option<MenuId>,
    tray_settings_id: Option<MenuId>,
    tray_quit_id: Option<MenuId>,
    hotkey_mgr: Option<GlobalHotKeyManager>,
    active_hotkey: Option<HotKey>,

    prompt_input: String,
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
    verify_status: Option<Result<String, String>>,
    /// Every model from this provider, once someone asked to see them.
    all_models: Option<(Provider, ModelList)>,
    model_search: String,
    pending_approval: Option<PendingApproval>,
    whisper_dl: Option<(String, u64, u64)>,
    whisper_dl_msg: Option<Result<String, String>>,
    gemini_voice_key_msg: Option<Result<String, String>>,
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
        let runtime = executor::spawn_runtime(cfg.clone(), ui_tx, repaint);

        // System tray
        let mut tray = None;
        let mut tray_show_id = None;
        let mut tray_numbers_id = None;
        let mut tray_settings_id = None;
        let mut tray_quit_id = None;
        if let Some((rgba, w, h)) = decode_app_icon() {
            if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, w, h) {
                let menu = Menu::new();
                let item_show =
                    MenuItem::new(format!("Show / Hide Glide ({})", cfg.hotkey), true, None);
                let item_numbers = MenuItem::new("Show / Hide Control Numbers", true, None);
                let item_settings = MenuItem::new("Settings", true, None);
                let item_quit = MenuItem::new("Quit Glide", true, None);
                tray_show_id = Some(item_show.id().clone());
                tray_numbers_id = Some(item_numbers.id().clone());
                tray_settings_id = Some(item_settings.id().clone());
                tray_quit_id = Some(item_quit.id().clone());
                let _ = menu.append(&item_show);
                let _ = menu.append(&item_numbers);
                let _ = menu.append(&item_settings);
                let _ = menu.append(&item_quit);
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

        // Global hotkey
        let hotkey_mgr = GlobalHotKeyManager::new().ok();
        let mut active_hotkey = None;
        if let Some(ref mgr) = hotkey_mgr {
            let hk = parse_hotkey(&cfg.hotkey);
            if mgr.register(hk).is_ok() {
                active_hotkey = Some(hk);
            }
        }

        let initial_view = start_view_override.unwrap_or_else(|| {
            if !cfg.setup_done && !cfg.has_key_for(cfg.provider) {
                ActiveView::SetupWelcome
            } else {
                ActiveView::Bar
            }
        });

        let monitors = glide_core::system::enum_monitors();
        let selected_screen = cfg.screen_index.min(monitors.len().saturating_sub(1));
        let mic_devices = audio_io::list_input_devices();

        Self {
            draft_cfg: cfg.clone(),
            draft_key_input: String::new(),
            draft_gemini_key_input: String::new(),
            cfg,
            runtime,
            ui_rx,
            own_hwnd,
            visible: true,
            current_size: init_size,
            _tray: tray,
            tray_show_id,
            tray_numbers_id,
            tray_settings_id,
            tray_quit_id,
            hotkey_mgr,
            active_hotkey,
            prompt_input: String::new(),
            focus_prompt: initial_view == ActiveView::Bar,
            bar_hovered: false,
            status_text: "Ready".to_string(),
            wave_mode: WaveMode::Idle,
            mic_active: false,
            numbers_count: 0,
            monitors,
            selected_screen,
            mic_devices,
            view: initial_view,
            reply_text: String::new(),
            error_text: None,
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

    fn drain_events(&mut self) {
        while let Ok(ev) = self.ui_rx.try_recv() {
            match ev {
                UiEvent::Status { text, wave } => {
                    self.status_text = text;
                    self.wave_mode = wave;
                }
                UiEvent::ReplyReset => {
                    self.reply_text.clear();
                    self.error_text = None;
                }
                UiEvent::ReplyDelta(delta) => {
                    self.reply_text.push_str(&delta);
                    if self.view != ActiveView::Approval {
                        self.view = ActiveView::Reply;
                    }
                }
                UiEvent::ReplyComplete(full) => {
                    if !full.trim().is_empty() {
                        self.reply_text = full;
                        self.view = ActiveView::Reply;
                    }
                    self.error_text = None;
                }
                UiEvent::Error(msg) => {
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
                    });
                    self.view = ActiveView::Approval;
                }
                UiEvent::MicState(on) => {
                    self.mic_active = on;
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
                    self.whisper_dl_msg = Some(Ok("Model deleted.".to_string()));
                }
            }
        }
    }

    fn poll_system_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if self.tray_show_id.as_ref() == Some(&ev.id) {
                self.toggle_visibility(ctx);
            } else if self.tray_numbers_id.as_ref() == Some(&ev.id) {
                let _ = self.runtime.cmd_tx.send(AppCommand::ToggleNumbers);
            } else if self.tray_settings_id.as_ref() == Some(&ev.id) {
                self.show_window(ctx);
                self.open_settings();
            } else if self.tray_quit_id.as_ref() == Some(&ev.id) {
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
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            if ev.state == HotKeyState::Pressed && active_hk_id == Some(ev.id) {
                self.toggle_visibility(ctx);
            }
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
        self.error_text = None;
        let _ = self.runtime.cmd_tx.send(AppCommand::SendPrompt(text));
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
        compute_window_size(
            self.view,
            self.mic_active,
            self.is_busy(),
            !self.prompt_input.is_empty() || self.numbers_count > 0,
            self.reply_text.len(),
            self.error_text.is_some(),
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
    // The Floating Bar (`bar.jpg`, `bar-listening.jpg`, `bar-typing.jpg`, `bar-working.jpg`)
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

        let busy = self.is_busy();
        let time = ui.input(|i| i.time);

        if self.view == ActiveView::Approval {
            // Exact `ask-pay.jpg` top strip: Sail + "Waiting for you" + mini swell + port-red Stop
            ui.painter().text(
                Pos2::new(bar_rect.left() + 48.0, bar_rect.center().y),
                Align2::LEFT_CENTER,
                "Waiting for you",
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
            if stop_square_button(&mut child, "Cancel (Esc)").clicked() {
                self.resolve_approval(false);
            }
            return;
        }

        if self.mic_active {
            // Exact `bar-listening.jpg`: Sail + smooth filled white/teal sea swell + port-red Stop square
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
            if stop_square_button(&mut child, "Stop listening (Esc)").clicked() {
                self.runtime.cancel_flag.store(true, Ordering::SeqCst);
                let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
            }
            return;
        }

        if busy {
            // Exact `bar-working.jpg`: Sail + short status phrase + beacon-teal arc spinner + port-red Stop
            ui.painter().text(
                Pos2::new(bar_rect.left() + 48.0, bar_rect.center().y),
                Align2::LEFT_CENTER,
                &self.status_text,
                font_regular(14.5),
                TEXT,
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
            if stop_square_button(&mut child, "Stop (Esc)").clicked() {
                self.runtime.cancel_flag.store(true, Ordering::SeqCst);
                let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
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
            "Say or type “click 1”..."
        } else if sheet_open && self.view == ActiveView::Reply {
            "Ask a follow-up..."
        } else {
            "Ask Glide..."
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
                if circle_button(&mut aux_ui, 30.0, FILL, FILL_HOVER, "Close", |p, c| {
                    draw_close_icon(p, c, 20.0, TEXT);
                })
                .clicked()
                {
                    self.view = ActiveView::Bar;
                    self.focus_prompt = true;
                }
            } else if circle_button(&mut aux_ui, 30.0, FILL, FILL_HOVER, "Settings", |p, c| {
                draw_sliders_icon(p, c, 20.0, TEXT);
            })
            .clicked()
            {
                self.open_settings();
            }
        }

        // Primary circular sea-blue Mic button (exact `bar.jpg`!)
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
            "Talk to Glide",
            |p, c| {
                draw_mic_icon(p, c, 18.0, TEXT);
            },
        )
        .clicked()
        {
            let _ = self.runtime.cmd_tx.send(AppCommand::ToggleMic);
        }
    }

    // ========================================================================
    // Reply Sheet (`bar-reply.jpg`)
    // ========================================================================
    fn draw_reply_sheet(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_bar_header(ui, ctx, true);
        let y = ui.cursor().top();
        ui.painter().line_segment(
            [Pos2::new(16.0, y), Pos2::new(BAR_SHEET_W - 16.0, y)],
            Stroke::new(1.0_f32, LINE),
        );

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                if let Some(ref err) = self.error_text {
                    ui.label(egui::RichText::new(err).color(STOP).font(font_regular(14.5)));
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
    }

    // ========================================================================
    // Approval Sheet (`ask-pay.jpg`)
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

        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.resolve_approval(false);
            return;
        }
        if settled
            && ui.input(|i| {
                i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::Enter)
            })
        {
            self.resolve_approval(true);
            return;
        }

        let title = pending.prompt.title.clone();
        let detail = if !pending.prompt.items.is_empty() {
            let items_str = pending
                .prompt
                .items
                .iter()
                .map(|i| match &i.cost_tag {
                    Some(tag) => format!("{} [{tag}]", i.summary),
                    None => i.summary.clone(),
                })
                .collect::<Vec<_>>()
                .join(" · ");
            if pending.prompt.reason.is_empty() {
                items_str
            } else {
                format!("{} — {}", pending.prompt.reason, items_str)
            }
        } else {
            pending.prompt.reason.clone()
        };

        self.draw_bar_header(ui, ctx, true);
        let y = ui.cursor().top();
        ui.painter().line_segment(
            [Pos2::new(16.0, y), Pos2::new(BAR_SHEET_W - 16.0, y)],
            Stroke::new(1.0_f32, LINE),
        );

        let mut decision: Option<bool> = None;

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new(&title)
                        .color(TEXT)
                        .font(font_semibold(17.5)),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&detail)
                            .color(TEXT_2)
                            .font(font_regular(14.0)),
                    )
                    .wrap(),
                );
                ui.add_space(14.0);

                // Side-by-side equal buttons matching `ask-pay.jpg`
                let btn_w = (ui.available_width() - 10.0) * 0.5;
                ui.horizontal(|ui| {
                    if quiet_button(ui, "Don’t do it", vec2(btn_w, 38.0)).clicked() {
                        decision = Some(false);
                    }
                    ui.add_space(2.0);
                    let allow_label = if settled { "Allow" } else { "Wait…" };
                    if primary_button(ui, allow_label, vec2(btn_w, 38.0), settled).clicked() {
                        decision = Some(true);
                    }
                });

                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new(format!(
                        "Click Allow to continue. Denies automatically in {:.0}s.",
                        remaining.ceil()
                    ))
                    .color(TEXT_2)
                    .font(font_regular(13.0)),
                );
            });

        if let Some(allow) = decision {
            self.resolve_approval(allow);
        }
    }

    // ========================================================================
    // Settings Drill-Down (`settings.jpg`, `settings-voice.jpg`, `settings-more.jpg`)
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
            "Back",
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
            "Close",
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
        if settings_nav_row(ui, "Your AI", Some(&ai_sub), None).clicked() {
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
                format!("Local Whisper · {label}")
            }
            SpeechMode::GeminiStt => "Gemini STT (cloud speech-to-text)".to_string(),
            SpeechMode::GeminiLive => "Gemini Live (voice & live screen)".to_string(),
        };
        if settings_nav_row(ui, "Voice", Some(&voice_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.draft_gemini_key_input.clear();
            self.gemini_voice_key_msg = None;
            self.mic_devices = audio_io::list_input_devices();
            self.view = ActiveView::SettingsVoice;
        }

        let ask_sub = if self.cfg.allow_all {
            "Allow everything (checks off)"
        } else {
            match self.cfg.review {
                ReviewMode::Matters => "Moving, sending, buying, deleting",
                ReviewMode::All => "Every click and keystroke",
                ReviewMode::Never => "Never asks",
            }
        };
        if settings_nav_row(ui, "Ask before", Some(ask_sub), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.view = ActiveView::SettingsAskBefore;
        }

        let scr_sub = format!(
            "Screen {} of {}",
            self.selected_screen + 1,
            self.monitors.len().max(1)
        );
        if settings_nav_row(ui, "Screen", Some(&scr_sub), None).clicked() {
            self.view = ActiveView::SettingsScreen;
        }

        if settings_nav_row(ui, "Shortcut", Some(&self.cfg.hotkey), None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.view = ActiveView::SettingsShortcut;
        }

        let mut login = self.cfg.open_at_login;
        if settings_toggle_row(ui, "Open at login", None, &mut login) {
            self.draft_cfg = self.cfg.clone();
            self.draft_cfg.open_at_login = login;
            self.save_config_now();
        }

        let ver = format!("Version {}", env!("CARGO_PKG_VERSION"));
        if settings_nav_row(ui, "More", None, Some(&ver)).clicked() {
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
        let main_env = main_p.env_key_name().unwrap_or("local");
        let main_status = self.draft_cfg.api_key_status(main_p);
        let gemini_status = self.draft_cfg.api_key_status(Provider::Gemini);
        let voice_note = match self.draft_cfg.speech_mode {
            SpeechMode::LocalWhisper => {
                "Only needed if Voice is set to Gemini STT or Live."
            }
            SpeechMode::GeminiStt => "Active now for Gemini STT (cloud transcription).",
            SpeechMode::GeminiLive => "Active now for Gemini Live (voice & live screen).",
        };
        let mut clicked_url: Option<&'static str> = None;

        egui::Frame::new()
            .fill(SURFACE_CARD)
            .stroke(Stroke::new(1.0_f32, LINE))
            .corner_radius(CornerRadius::same(RADIUS_CARD))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("API keys — what each key is for")
                        .color(TEXT)
                        .font(font_semibold(13.5)),
                );
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Main AI (screen & actions)")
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
                    egui::RichText::new(format!(
                        "{} · {main_env} — Reads screenshots & chooses actions.",
                        main_p.label()
                    ))
                    .color(TEXT_3)
                    .font(font_regular(13.0)),
                );
                if let Some((url, name)) = main_p.api_key_url() {
                    ui.add_space(2.0);
                    if link_button(ui, &format!("Get key on {name}"), url).clicked() {
                        clicked_url = Some(url);
                    }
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
                        egui::RichText::new("Voice / Speech (Gemini)")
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
                    egui::RichText::new(format!(
                        "Google Gemini · GEMINI_API_KEY — {voice_note}"
                    ))
                    .color(TEXT_3)
                    .font(font_regular(13.0)),
                );
                if let Some((url, name)) = Provider::Gemini.api_key_url() {
                    ui.add_space(2.0);
                    if link_button(ui, &format!("Get key on {name}"), url).clicked() {
                        clicked_url = Some(url);
                    }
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
                        egui::RichText::new("Gemini Voice API key")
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
                    "Uses GEMINI_API_KEY — shared with Google Gemini in Your AI."
                        .to_string()
                } else {
                    format!(
                        "Uses GEMINI_API_KEY for Voice only (shared with Google Gemini in Your AI). Your main AI stays {}.",
                        main_p.label()
                    )
                };
                ui.label(
                    egui::RichText::new(note)
                        .color(TEXT_3)
                        .font(font_regular(13.0)),
                );
                if let Some((url, name)) = Provider::Gemini.api_key_url() {
                    ui.add_space(4.0);
                    if link_button(ui, &format!("Get Gemini API key on {name}"), url).clicked() {
                        open_url = Some(url);
                    }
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
                                        "Saved — paste to replace"
                                    } else {
                                        "Paste GEMINI_API_KEY..."
                                    })
                                    .desired_width(input_w - 20.0),
                            );
                        });
                    ui.add_space(8.0);
                    let can_save = !self.draft_gemini_key_input.trim().is_empty();
                    if primary_button(ui, "Save key", vec2(84.0, 34.0), can_save).clicked() {
                        match self
                            .draft_cfg
                            .set_api_key(Provider::Gemini, &self.draft_gemini_key_input)
                        {
                            Ok(()) => {
                                self.draft_gemini_key_input.clear();
                                self.save_config_now();
                                self.gemini_voice_key_msg =
                                    Some(Ok("Gemini Voice key saved (encrypted).".to_string()));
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

    /// Every model the provider has, with a search field, after a button press.
    fn draw_all_models(&mut self, ui: &mut egui::Ui) {
        let provider = self.draft_cfg.provider;
        ui.add_space(8.0);
        let list = match &self.all_models {
            Some((shown, list)) if *shown == provider => list,
            _ => {
                if quiet_button(ui, "Show all models", vec2(150.0, 32.0)).clicked() {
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
                    egui::RichText::new(format!("Getting the list from {}…", provider.label()))
                        .color(TEXT_3)
                        .font(font_regular(13.0)),
                );
                return;
            }
            ModelList::Failed(e) => {
                ui.label(egui::RichText::new(e).color(STOP).font(font_regular(13.0)));
                ui.add_space(4.0);
                if quiet_button(ui, "Try again", vec2(110.0, 32.0)).clicked() {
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
                        .hint_text(format!("Search {} models", models.len()))
                        .desired_width(f32::INFINITY),
                );
            });
        ui.add_space(4.0);
        let query = self.model_search.trim().to_lowercase();
        let found: Vec<_> = models
            .iter()
            .filter(|m| query.split_whitespace().all(|w| m.id.to_lowercase().contains(w)))
            .collect();
        if found.is_empty() {
            ui.label(
                egui::RichText::new("Nothing found. Try another name.")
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
                for m in &found[rows] {
                    ui.horizontal(|ui| {
                        ui.set_height(24.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let warning = m.fit.warning();
                            if !warning.is_empty() {
                                ui.label(
                                    egui::RichText::new(warning).color(WARN).font(font_regular(13.0)),
                                );
                            }
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let on = self.draft_cfg.model.trim() == m.id;
                                let text = egui::RichText::new(&m.id).font(font_mono(13.0));
                                let row = egui::Button::new(text).selected(on).frame(on).truncate();
                                if ui.add(row).on_hover_text(&m.id).clicked() {
                                    picked = Some(m.id.clone());
                                }
                            });
                        });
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
        self.draw_subpage_header(ui, ctx, "Your AI");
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
                            egui::RichText::new("Main AI provider")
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
                            egui::RichText::new("Model")
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                        ui.add_space(4.0);
                        let provider = self.draft_cfg.provider;
                        let choices = models::choices(provider);
                        if !choices.is_empty() {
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
                        }
                        egui::Frame::new()
                            .fill(WELL)
                            .corner_radius(CornerRadius::same(RADIUS_TILE))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.draft_cfg.model)
                                        .frame(false)
                                        .font(font_mono(13.5))
                                        .hint_text(if choices.is_empty() {
                                            "Model name on your server"
                                        } else {
                                            "Or type another model"
                                        })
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
                        if provider != Provider::Here {
                            self.draw_all_models(ui);
                        }

                        ui.add_space(10.0);
                        if self.draft_cfg.provider.needs_key() {
                            let has = self.draft_cfg.has_key_for(self.draft_cfg.provider);
                            let env_name = self
                                .draft_cfg
                                .provider
                                .env_key_name()
                                .unwrap_or("API_KEY");
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} API key ({env_name}) — for main AI",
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
                                                "Saved (encrypted) — paste to replace"
                                            } else {
                                                "Paste API key..."
                                            })
                                            .desired_width(f32::INFINITY),
                                    );
                                });
                            ui.add_space(4.0);
                            let purpose_hint = if self.draft_cfg.provider == Provider::Gemini {
                                "Reads screenshots & runs actions. Also used for Gemini STT and Gemini Live in Voice."
                            } else {
                                "Reads screenshots & runs actions. Gemini Voice uses GEMINI_API_KEY in Settings → Voice."
                            };
                            ui.label(
                                egui::RichText::new(purpose_hint)
                                    .color(TEXT_3)
                                    .font(font_regular(13.0)),
                            );
                            if let Some((url, name)) = self.draft_cfg.provider.api_key_url() {
                                ui.add_space(4.0);
                                if link_button(ui, &format!("Get {name} API key"), url).clicked() {
                                    ai_clicked_url = Some(url);
                                }
                            }
                        } else if self.draft_cfg.provider == Provider::Ollama {
                            ui.label(
                                egui::RichText::new("Ollama address (no API key needed)")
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
                                        egui::TextEdit::singleline(
                                            &mut self.draft_cfg.ollama_base_url,
                                        )
                                        .frame(false)
                                        .font(font_mono(13.5))
                                        .desired_width(f32::INFINITY),
                                    );
                                });
                            ui.add_space(4.0);
                            if link_button(
                                ui,
                                "Download Ollama (ollama.com)",
                                "https://ollama.com/download",
                            )
                            .clicked()
                            {
                                ai_clicked_url = Some("https://ollama.com/download");
                            }
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "Local .gguf model file (no API key needed)",
                                )
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                            );
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                egui::Frame::new()
                                    .fill(WELL)
                                    .corner_radius(CornerRadius::same(RADIUS_TILE))
                                    .inner_margin(egui::Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.draft_cfg.local_model_path,
                                            )
                                            .frame(false)
                                            .font(font_mono(13.0))
                                            .desired_width(248.0),
                                        );
                                    });
                                if quiet_button(ui, "Browse", vec2(74.0, 34.0)).clicked() {
                                    if let Some(p) = overlay::pick_gguf_file() {
                                        self.draft_cfg.local_model_path = p;
                                    }
                                }
                            });
                        }

                        if self.draft_cfg.provider == Provider::Custom {
                            ui.add_space(10.0);
                            ui.label(
                                egui::RichText::new("Base URL")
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
                                        egui::TextEdit::singleline(
                                            &mut self.draft_cfg.custom_base_url,
                                        )
                                        .frame(false)
                                        .font(font_mono(13.5))
                                        .hint_text("https://gateway.example.com/v1")
                                        .desired_width(f32::INFINITY),
                                    );
                                });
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
                    if quiet_button(ui, "Test", vec2(90.0, 36.0)).clicked() {
                        let mut test_cfg = self.draft_cfg.clone();
                        let set = if self.draft_key_input.trim().is_empty() {
                            Ok(())
                        } else {
                            test_cfg.set_api_key(test_cfg.provider, &self.draft_key_input)
                        };
                        match set {
                            Ok(()) => {
                                self.verify_status =
                                    Some(Ok(format!("Testing {}…", test_cfg.model.trim())));
                                let _ =
                                    self.runtime.cmd_tx.send(AppCommand::VerifyConfig(test_cfg));
                            }
                            Err(e) => self.verify_status = Some(Err(e)),
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if primary_button(ui, "Save", vec2(110.0, 36.0), true).clicked()
                            && self.keep_typed_key()
                        {
                            // Per PRODUCT.md AI-6 & SECURITY.md: switching AI resets "Never" back to "Only when it matters"
                            // and turns off "Share button names".
                            if self.draft_cfg.provider != self.cfg.provider {
                                if self.draft_cfg.review == ReviewMode::Never {
                                    self.draft_cfg.review = ReviewMode::Matters;
                                }
                                self.draft_cfg.share_controls = false;
                            }
                            self.draft_cfg.setup_done = true;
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
        self.draw_subpage_header(ui, ctx, "Voice");

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let lang_idx = match self.draft_cfg.language {
                    Language::Auto => 0,
                    Language::Sv => 1,
                    Language::En => 2,
                };
                if let Some(pick) =
                    segmented_row(ui, "Language", &["Auto", "Svenska", "English"], lang_idx)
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
                            egui::RichText::new("Speech engine")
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
                            "Local Whisper",
                            "Offline on this PC · audio never leaves your PC",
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
                            "Cloud speech-to-text · audio only, then main AI",
                            Some("Cloud"),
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
                            "Live voice & screen · streaming audio + video",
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
                            "Act while speaking",
                            Some("Run safe local commands mid-sentence"),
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
                                    egui::RichText::new("Speech model (local Whisper)")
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
                                                        egui::RichText::new(spec.detail)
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
                                                                "Cancel",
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
                                                                    egui::RichText::new("In use")
                                                                        .color(OK)
                                                                        .font(font_semibold(13.0)),
                                                                );
                                                            } else if primary_button(
                                                                ui,
                                                                "Use",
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
                                                                    "Delete",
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
                                                            "Download",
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
                                                    egui::RichText::new(format!(
                                                        "{done_mb:.0} / {tot_mb:.0} MB downloaded"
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
                                    egui::RichText::new("Transcription model")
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
                                                .hint_text("Custom Gemini model id")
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
                                        "Only your finished voice clip is sent to Google Gemini for text transcription. Screenshots are only sent to your main AI.",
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
                                    egui::RichText::new("Live model")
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
                                                .hint_text("Custom Gemini Live model id")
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
                                    egui::RichText::new("Voice")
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

                        let reply_idx = if self.draft_cfg.gemini_live_reply_audio {
                            0
                        } else {
                            1
                        };
                        if let Some(pick) = segmented_row(
                            ui,
                            "Reply mode",
                            &["Voice & text", "Text only"],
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
                            "Live video speed",
                            &["1 fps", "2 fps", "4 fps"],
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
                                        "Streams mic audio and screen frames to Google Gemini Live. Live transcripts show what it heard and said.",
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
                            egui::RichText::new("Microphone")
                                .color(TEXT_2)
                                .font(font_regular(13.0)),
                        );
                        ui.add_space(6.0);
                        let cur_mic = if self.draft_cfg.mic_device.is_empty() {
                            "System default"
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
                                        "System default",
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
                    });
            });
    }

    fn draw_settings_ask_before(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, "Ask before");
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                if radio_choice_row(
                    ui,
                    self.draft_cfg.review == ReviewMode::Matters,
                    "Only when it matters",
                    "Moving, sending, buying, deleting",
                    Some("Suggested"),
                )
                .clicked()
                {
                    self.draft_cfg.review = ReviewMode::Matters;
                    self.save_config_now();
                }
                if radio_choice_row(
                    ui,
                    self.draft_cfg.review == ReviewMode::All,
                    "Every click and keystroke",
                    "Asks before clicks, typing and most shortcuts",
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
                    "Never",
                    "Never asks on AI actions (numbered clicks and sensitive workflows still ask)",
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
                    "Allow everything",
                    Some("Disable all prompts, target/focus/takeover checks and app blocks"),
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
                                        "All safety checks are off on this PC. Press Stop or Esc at any time to interrupt.",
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
        self.draw_subpage_header(ui, ctx, "Screen");
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                let mons = self.monitors.clone();
                for (i, m) in mons.iter().enumerate() {
                    let title = if m.primary {
                        format!("Screen {} (Main)", i + 1)
                    } else {
                        format!("Screen {}", i + 1)
                    };
                    let sub = format!("{} × {}", m.width, m.height);
                    if radio_choice_row(ui, self.selected_screen == i, &title, &sub, None).clicked()
                    {
                        self.selected_screen = i;
                        let _ = self.runtime.cmd_tx.send(AppCommand::SelectScreen(i));
                    }
                }
            });
    }

    fn draw_settings_shortcut(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.draw_subpage_header(ui, ctx, "Shortcut");
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(8, 8))
            .show(ui, |ui| {
                for hk in HOTKEY_CHOICES {
                    if radio_choice_row(
                        ui,
                        self.draft_cfg.hotkey == hk,
                        hk,
                        "Open or hide Glide from anywhere",
                        if hk == "Ctrl+Space" {
                            Some("Suggested")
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
        self.draw_subpage_header(ui, ctx, "More");

        let mut share_controls = self.draft_cfg.share_controls;
        if settings_toggle_row(
            ui,
            "Share button names",
            Some("Let AI click buttons by name (also active with Allow everything)"),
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
            "AI cursor speed",
            &["Slow", "Normal", "Fast", "Instant"],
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
            "Overlay style",
            &["Fairway", "Ocean", "Contrast", "Amber"],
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
            "Show numbered controls",
            Some("Label buttons on the active window (“visa nummer”)"),
            None,
        )
        .clicked()
        {
            let _ = self.runtime.cmd_tx.send(AppCommand::ToggleNumbers);
            self.view = ActiveView::Bar;
        }

        if settings_nav_row(
            ui,
            "Check my computer",
            Some("Verify displays, DPAPI, UIA and local Whisper"),
            None,
        )
        .clicked()
        {
            let _ = self.runtime.cmd_tx.send(AppCommand::RunSelfCheck);
        }

        if settings_nav_row(ui, "Set up again", None, None).clicked() {
            self.draft_cfg = self.cfg.clone();
            self.draft_key_input.clear();
            self.view = ActiveView::SetupWelcome;
        }

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.label(
                    egui::RichText::new("Instructions")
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
                                .hint_text("How Glide should work with you...")
                                .desired_width(f32::INFINITY),
                        );
                        if resp.lost_focus() {
                            self.save_config_now();
                        }
                    });
            });
    }

    // ========================================================================
    // Sea-Chart Welcome & Setup (`welcome.jpg`, `ai.jpg`, `key-google.jpg`)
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
            "Skip to bar",
            |p, c| {
                draw_close_icon(p, c, 20.0, TEXT);
            },
        )
        .clicked()
        {
            self.cfg.setup_done = true;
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

        // Preview floating bar in center of chart (matching `welcome.jpg`!)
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
            "Put my screenshots in a folder",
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

        // Display heading bottom-left (exact `welcome.jpg`)
        let tx = full.left() + 52.0;
        ui.painter().text(
            Pos2::new(tx, full.bottom() - 168.0),
            Align2::LEFT_TOP,
            "Your computer,\nby voice",
            font_semibold(34.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.bottom() - 78.0),
            Align2::LEFT_TOP,
            "Say what you want, or type it. Glide sees your screen\nand does the clicking.",
            font_regular(15.0),
            TEXT_2,
        );

        // Signal-yellow main button bottom-right (Rule 1)
        let btn_rect = Rect::from_min_size(
            Pos2::new(full.right() - 156.0, full.bottom() - 62.0),
            vec2(124.0, 40.0),
        );
        let mut btn_ui = ui.new_child(egui::UiBuilder::new().max_rect(btn_rect));
        if primary_button(&mut btn_ui, "Set up Glide", vec2(124.0, 40.0), true).clicked() {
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
            "Choose your AI",
            font_semibold(30.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.top() + 78.0),
            Align2::LEFT_TOP,
            "It reads your screen and works out the steps. You can switch any time.",
            font_regular(14.5),
            TEXT_2,
        );

        // Exact `ai.jpg` 2-column card layout: big featured card on left + 3 stacked cards on right
        let cards_top = full.top() + 118.0;
        let left_card = Rect::from_min_size(Pos2::new(tx, cards_top), vec2(246.0, 236.0));
        let lr = ui.interact(left_card, ui.id().with("card_gemini"), Sense::click());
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
        // "Best for most people" pill top-right inside card
        let pill = Rect::from_min_size(
            Pos2::new(left_card.right() - 140.0, left_card.top() + 16.0),
            vec2(124.0, 24.0),
        );
        ui.painter()
            .rect_filled(pill, CornerRadius::same(RADIUS_CONTROL), FILL);
        ui.painter().text(
            pill.center(),
            Align2::CENTER_CENTER,
            "Best for most people",
            font_semibold(12.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(left_card.left() + 18.0, left_card.bottom() - 88.0),
            Align2::LEFT_TOP,
            "Use Google Gemini",
            font_semibold(21.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(left_card.left() + 18.0, left_card.bottom() - 56.0),
            Align2::LEFT_TOP,
            "Fast vision & full-duplex live voice\nwith your own API key.",
            font_regular(13.5),
            TEXT_2,
        );
        if lr.clicked() {
            self.draft_cfg.provider = Provider::Gemini;
            self.draft_cfg.model = Provider::Gemini.default_model().to_string();
            self.view = ActiveView::SetupKey;
        }

        // Right 3 stacked cards
        let right_x = left_card.right() + 14.0;
        let right_w = full.right() - 48.0 - right_x;
        let choices: [(&str, &str, Provider); 3] = [
            (
                "Use an API key",
                "OpenAI, DeepSeek, OpenRouter and more.",
                Provider::OpenAi,
            ),
            (
                "Connect Ollama",
                "Run vision models locally via Ollama.",
                Provider::Ollama,
            ),
            (
                "Keep it on this PC",
                "Private and free with local llama-server.",
                Provider::Here,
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

        let heading = if self.draft_cfg.provider.needs_key() {
            "Paste your API key"
        } else if self.draft_cfg.provider == Provider::Ollama {
            "Connect to Ollama"
        } else {
            "Choose a local model"
        };
        ui.painter().text(
            Pos2::new(tx, full.top() + 36.0),
            Align2::LEFT_TOP,
            heading,
            font_semibold(30.0),
            TEXT,
        );
        ui.painter().text(
            Pos2::new(tx, full.top() + 78.0),
            Align2::LEFT_TOP,
            "You can change your AI or switch models any time in Settings.",
            font_regular(14.5),
            TEXT_2,
        );

        // Dark card container matching `key-google.jpg`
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

        if self.draft_cfg.provider.needs_key() {
            // Provider quick-switch pills when using API key
            inner_ui.horizontal(|ui| {
                for p in [
                    Provider::Gemini,
                    Provider::OpenAi,
                    Provider::DeepSeek,
                    Provider::OpenRouter,
                ] {
                    let sel = self.draft_cfg.provider == p;
                    let r = if sel {
                        primary_button(ui, p.label(), vec2(112.0, 28.0), true)
                    } else {
                        quiet_button(ui, p.label(), vec2(112.0, 28.0))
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
                            .hint_text("Paste API key...")
                            .desired_width(f32::INFINITY),
                    );
                });
            inner_ui.add_space(8.0);
            inner_ui.label(
                egui::RichText::new(format!(
                    "Encrypted with Windows DPAPI. Only ever sent to {}, never to anyone else.",
                    self.draft_cfg.provider.label()
                ))
                .color(OK)
                .font(font_regular(13.0)),
            );
            if let Some((url, name)) = self.draft_cfg.provider.api_key_url() {
                inner_ui.add_space(6.0);
                if link_button(&mut inner_ui, &format!("Get your API key on {name}"), url).clicked()
                {
                    setup_clicked_url = Some(url);
                }
            }
        } else if self.draft_cfg.provider == Provider::Ollama {
            egui::Frame::new()
                .fill(WELL)
                .corner_radius(CornerRadius::same(RADIUS_TILE))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(&mut inner_ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.draft_cfg.ollama_base_url)
                            .frame(false)
                            .font(font_mono(14.0))
                            .desired_width(f32::INFINITY),
                    );
                });
            inner_ui.add_space(10.0);
            inner_ui.label(
                egui::RichText::new("Everything stays on your local network.")
                    .color(OK)
                    .font(font_regular(13.0)),
            );
            inner_ui.add_space(6.0);
            if link_button(
                &mut inner_ui,
                "Download Ollama (ollama.com)",
                "https://ollama.com/download",
            )
            .clicked()
            {
                setup_clicked_url = Some("https://ollama.com/download");
            }
        } else {
            inner_ui.horizontal(|ui| {
                egui::Frame::new()
                    .fill(WELL)
                    .corner_radius(CornerRadius::same(RADIUS_TILE))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_cfg.local_model_path)
                                .frame(false)
                                .font(font_mono(13.5))
                                .hint_text(r"C:\models\qwen2.5-vl.gguf")
                                .desired_width(356.0),
                        );
                    });
                if quiet_button(ui, "Browse", vec2(84.0, 38.0)).clicked() {
                    if let Some(p) = overlay::pick_gguf_file() {
                        self.draft_cfg.local_model_path = p;
                    }
                }
            });
            inner_ui.add_space(10.0);
            inner_ui.label(
                egui::RichText::new("Runs privately on this PC using bundled llama-server.exe.")
                    .color(OK)
                    .font(font_regular(13.0)),
            );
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
        if primary_button(&mut cont_ui, "Continue", vec2(120.0, 40.0), true).clicked()
            && self.keep_typed_key()
        {
            self.draft_cfg.setup_done = true;
            self.save_config_now();
            self.view = ActiveView::Bar;
            self.focus_prompt = true;
        }
        if let Some(url) = setup_clicked_url {
            self.open_external_link(url, false);
        }
    }
}

impl eframe::App for GlideApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.track_target_window();
        self.drain_events();
        self.poll_system_events(ctx);
        self.sync_window_geometry(ctx);

        if self.view != ActiveView::Approval && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.is_busy() || self.mic_active || self.numbers_count > 0 {
                self.runtime.cancel_flag.store(true, Ordering::SeqCst);
                let _ = self.runtime.cmd_tx.send(AppCommand::StopAll);
            } else if !matches!(
                self.view,
                ActiveView::Bar
                    | ActiveView::SetupWelcome
                    | ActiveView::SetupChooseAi
                    | ActiveView::SetupKey
            ) {
                self.view = ActiveView::Bar;
                self.focus_prompt = true;
            }
        }

        if self.wave_mode != WaveMode::Idle
            || self.view == ActiveView::Approval
            || self.view == ActiveView::SetupWelcome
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
            }
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.runtime.cmd_tx.send(AppCommand::Shutdown);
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
    let llama_found = servers::LlamaManager::is_bundled();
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
        "llama_bundled": llama_found,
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
    let start_view_override = if args.iter().any(|a| a == "--preview-bar") {
        Some(ActiveView::Bar)
    } else if args.iter().any(|a| a == "--preview-settings") {
        Some(ActiveView::SettingsRoot)
    } else if args.iter().any(|a| a == "--preview-welcome") {
        Some(ActiveView::SetupWelcome)
    } else {
        None
    };

    glide_core::system::set_dpi_aware();
    let cfg = AppConfig::load();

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
        || (start_view_override.is_none() && !cfg.setup_done && !cfg.has_key_for(cfg.provider));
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
            Ok(Box::new(GlideApp::new(
                cc,
                cfg,
                vec2(init_w, init_h),
                allow_capture,
                start_view_override,
            )))
        }),
    )
}

/// Pure window-size computation — intentionally independent of pointer hover so
/// hovering the bar can NEVER trigger a resize/reposition oscillation loop.
fn compute_window_size(
    view: ActiveView,
    mic_active: bool,
    busy: bool,
    has_input_or_numbers: bool,
    reply_len: usize,
    has_error: bool,
) -> egui::Vec2 {
    match view {
        ActiveView::SetupWelcome | ActiveView::SetupChooseAi | ActiveView::SetupKey => {
            vec2(SETUP_W, SETUP_H)
        }
        ActiveView::Bar => {
            let w = if mic_active {
                BAR_IDLE_W
            } else if busy {
                336.0
            } else if has_input_or_numbers {
                BAR_TYPING_W
            } else {
                BAR_IDLE_W
            };
            vec2(w, BAR_H)
        }
        ActiveView::Reply => {
            let lines = (reply_len as f32 / 46.0).ceil().clamp(2.0, 12.0);
            let err_h = if has_error { 54.0 } else { 0.0 };
            let h = (BAR_H + 30.0 + lines * 20.0 + err_h).clamp(112.0, 320.0);
            vec2(BAR_SHEET_W, h)
        }
        ActiveView::Approval => vec2(BAR_SHEET_W, 214.0),
        ActiveView::SettingsRoot => vec2(BAR_SHEET_W, BAR_H + 362.0),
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
    fn bar_size_is_stable_and_never_oscillates_on_hover() {
        let idle = compute_window_size(ActiveView::Bar, false, false, false, 0, false);
        assert_eq!(idle, vec2(BAR_IDLE_W, BAR_H));
        // Hover is not even a parameter of compute_window_size, guaranteeing zero hover oscillation.
        let typing = compute_window_size(ActiveView::Bar, false, false, true, 0, false);
        assert_eq!(typing, vec2(BAR_TYPING_W, BAR_H));
        let listening = compute_window_size(ActiveView::Bar, true, false, false, 0, false);
        assert_eq!(listening, vec2(BAR_IDLE_W, BAR_H));
    }
}
