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

use crate::audio_io::{AudioPlayer, MicCapture, MicEvent};
use crate::config::{AppConfig, Provider, ReviewMode, WorkflowStore};
use crate::overlay::{NumberBadge, OverlayAnnotation, OverlayHandle};
use crate::providers::{
    build_system_prompt, call_provider, spawn_gemini_live, verify_connection, ChatMessage,
    LiveClientInput, LiveServerEvent,
};
use crate::servers::{LlamaManager, UiaClient, UiaControlItem, WhisperManager};
use crate::theme::WaveMode;
use glide_core::bounds::{guard_key_area, KeyAreaResult};
use glide_core::commands::StepOut;
use glide_core::controls::LayoutInput;
use glide_core::numbers_cmd::NumberCmd;
use glide_core::system::MonitorRect;
use glide_core::validate::Step;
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
    ApprovalNeeded(ApprovalPrompt),
    MicState(bool),
    NumbersActive(usize),
    MonitorsUpdated(Vec<MonitorRect>, usize),
    VerifyResult(Result<String, String>),
    DiagnosticReport(String),
}

pub enum AppCommand {
    SendPrompt(String),
    StopAll,
    ToggleMic,
    ToggleNumbers,
    UpdateConfig(AppConfig),
    SelectScreen(usize),
    VerifyConfig(AppConfig),
    RunSelfCheck,
    Shutdown,
}

pub struct RuntimeHandle {
    pub cmd_tx: mpsc::UnboundedSender<AppCommand>,
    pub cancel_flag: Arc<AtomicBool>,
    pub audio_level: Arc<AtomicU32>,
    pub last_target_hwnd: Arc<AtomicU64>,
}

#[derive(Default)]
struct NumberOverlayState {
    active: bool,
    targets: Vec<UiaControlItem>,
    mon: Option<MonitorRect>,
}

/// Start the Tokio background worker that owns audio I/O, overlays, local servers, AI providers, and Win32 execution.
pub fn spawn_runtime(
    initial_cfg: AppConfig,
    ui_tx: std::sync::mpsc::Sender<UiEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
) -> RuntimeHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<AppCommand>();
    let cancel_flag = Arc::new(AtomicBool::new(false));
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
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());

            let cfg = Arc::new(Mutex::new(initial_cfg));
            let whisper = Arc::new(Mutex::new(WhisperManager::new()));
            let llama = Arc::new(Mutex::new(LlamaManager::new()));
            let uia = Arc::new(Mutex::new(UiaClient::new()));
            let history = Arc::new(Mutex::new(Vec::<ChatMessage>::new()));
            let workflows = Arc::new(Mutex::new(WorkflowStore::load()));
            let numbers = Arc::new(Mutex::new(NumberOverlayState::default()));
            let overlay = OverlayHandle::spawn();

            let mut active_mic: Option<MicCapture> = None;
            let mut active_live_tx: Option<mpsc::UnboundedSender<LiveClientInput>> = None;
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
                let idx = c.screen_index.min(monitors.len().saturating_sub(1));
                emit(UiEvent::MonitorsUpdated(monitors, idx));
            }

            // Video frame ticker for Gemini Live mode (1 fps)
            let mut live_video_tick = tokio::time::interval(std::time::Duration::from_secs(1));
            live_video_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    Some(cmd) = cmd_rx.recv() => {
                        match cmd {
                            AppCommand::Shutdown => {
                                cancel_bg.store(true, Ordering::SeqCst);
                                overlay.shutdown();
                                if let Some(m) = active_mic.take() { m.stop_and_flush(); }
                                if let Some(ltx) = active_live_tx.take() { let _ = ltx.send(LiveClientInput::Stop); }
                                whisper.lock().await.stop().await;
                                llama.lock().await.stop().await;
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
                                if let Some(m) = active_mic.take() { m.stop_and_flush(); }
                                if let Some(ltx) = active_live_tx.take() { let _ = ltx.send(LiveClientInput::Stop); }
                                active_player = None;
                                level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                emit(UiEvent::MicState(false));
                                emit(UiEvent::Status { text: "Stopped.".into(), wave: WaveMode::Idle });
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
                            AppCommand::RunSelfCheck => {
                                let report = run_diagnostics(&cfg, &uia).await;
                                emit(UiEvent::DiagnosticReport(report));
                            }
                            AppCommand::ToggleMic => {
                                if active_mic.is_some() {
                                    if let Some(m) = active_mic.take() {
                                        m.stop_and_flush();
                                    }
                                    if let Some(ltx) = active_live_tx.take() {
                                        let _ = ltx.send(LiveClientInput::Stop);
                                    }
                                    if let Some(ref p) = active_player {
                                        p.interrupt();
                                    }
                                    active_player = None;
                                    level_bg.store(0.0f32.to_bits(), Ordering::Relaxed);
                                    emit(UiEvent::MicState(false));
                                    emit(UiEvent::Status { text: "Ready".into(), wave: WaveMode::Idle });
                                } else {
                                    let c = cfg.lock().await.clone();
                                    let use_live = c.provider == Provider::Gemini && c.voice_live && c.api_key(Provider::Gemini).is_some();
                                    if use_live {
                                        let key = c.api_key(Provider::Gemini).unwrap();
                                        let mons = glide_core::system::enum_monitors();
                                        let mon = mons.get(c.screen_index).copied().unwrap_or(mons[0]);
                                        let sys = build_system_prompt(&c, &format!("Screen {} ({}x{})", mon.index + 1, mon.width, mon.height));
                                        let (ltx, lrx) = mpsc::unbounded_channel();
                                        spawn_gemini_live(key, sys, lrx, live_ev_tx.clone());
                                        active_live_tx = Some(ltx);
                                        active_player = AudioPlayer::start(level_bg.clone()).ok();
                                    }
                                    let pref = if c.mic_device.trim().is_empty() {
                                        None
                                    } else {
                                        Some(c.mic_device.as_str())
                                    };
                                    match MicCapture::start(16_000, use_live, pref, level_bg.clone(), mic_tx.clone()) {
                                        Ok(mic) => {
                                            active_mic = Some(mic);
                                            emit(UiEvent::MicState(true));
                                            emit(UiEvent::Status {
                                                text: if use_live { "Gemini Live listening…".into() } else { "Listening (local Whisper)…".into() },
                                                wave: WaveMode::Listening,
                                            });
                                        }
                                        Err(e) => {
                                            active_live_tx = None;
                                            emit(UiEvent::Error(e));
                                            emit(UiEvent::MicState(false));
                                        }
                                    }
                                }
                            }
                            AppCommand::SendPrompt(prompt) => {
                                let trimmed = prompt.trim().to_string();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                if glide_core::commands::spoken_stop(&trimmed) {
                                    cancel_bg.store(true, Ordering::SeqCst);
                                    overlay.clear();
                                    hide_numbers(&numbers, &overlay, &ui_tx, &repaint).await;
                                    emit(UiEvent::Status { text: "Stopped.".into(), wave: WaveMode::Idle });
                                    continue;
                                }

                                cancel_bg.store(false, Ordering::SeqCst);
                                spawn_prompt_task(
                                    trimmed,
                                    &cfg,
                                    &http,
                                    &llama,
                                    &uia,
                                    &history,
                                    &workflows,
                                    &numbers,
                                    &overlay,
                                    &target_bg,
                                    &cancel_bg,
                                    &ui_tx,
                                    &repaint,
                                );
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
                            MicEvent::UtteranceWav(wav) => {
                                let lang = cfg.lock().await.language.code().to_string();
                                emit(UiEvent::Status { text: "Transcribing locally…".into(), wave: WaveMode::Thinking });
                                let res = whisper.lock().await.transcribe(wav, &lang).await;
                                match res {
                                    Ok(text) => {
                                        let clean = text.trim();
                                        if !clean.is_empty() && !clean.starts_with('[') && !clean.starts_with('(') {
                                            if glide_core::commands::spoken_stop(clean) {
                                                cancel_bg.store(true, Ordering::SeqCst);
                                                overlay.clear();
                                                emit(UiEvent::Status { text: "Stopped.".into(), wave: WaveMode::Idle });
                                            } else {
                                                cancel_bg.store(false, Ordering::SeqCst);
                                                spawn_prompt_task(
                                                    clean.to_string(),
                                                    &cfg,
                                                    &http,
                                                    &llama,
                                                    &uia,
                                                    &history,
                                                    &workflows,
                                                    &numbers,
                                                    &overlay,
                                                    &target_bg,
                                                    &cancel_bg,
                                                    &ui_tx,
                                                    &repaint,
                                                );
                                            }
                                        } else {
                                            emit(UiEvent::Status { text: "Listening (local Whisper)…".into(), wave: WaveMode::Listening });
                                        }
                                    }
                                    Err(e) => {
                                        emit(UiEvent::Error(e));
                                        emit(UiEvent::Status { text: "Ready".into(), wave: WaveMode::Idle });
                                    }
                                }
                            }
                        }
                    }

                    Some(live_ev) = live_ev_rx.recv() => {
                        match live_ev {
                            LiveServerEvent::Ready => {
                                emit(UiEvent::Status { text: "Gemini Live connected".into(), wave: WaveMode::Listening });
                            }
                            LiveServerEvent::AudioPcm24k(pcm) => {
                                if let Some(ref p) = active_player {
                                    p.push_pcm16(&pcm, 24_000);
                                }
                                emit(UiEvent::Status { text: "Speaking…".into(), wave: WaveMode::Speaking });
                            }
                            LiveServerEvent::TextDelta(t) => {
                                emit(UiEvent::ReplyDelta(t));
                            }
                            LiveServerEvent::Interrupted => {
                                if let Some(ref p) = active_player {
                                    p.interrupt();
                                }
                                emit(UiEvent::Status { text: "Listening…".into(), wave: WaveMode::Listening });
                            }
                            LiveServerEvent::ToolCall { id, steps } => {
                                let c = cfg.lock().await.clone();
                                let res_str = execute_validated_batch(
                                    steps,
                                    &c,
                                    BatchOrigin::Model,
                                    &uia,
                                    &overlay,
                                    &target_bg,
                                    &cancel_bg,
                                    &ui_tx,
                                    &repaint,
                                ).await.unwrap_or_else(|e| format!("Blocked: {e}"));
                                if let Some(ref ltx) = active_live_tx {
                                    let _ = ltx.send(LiveClientInput::ToolResponse { id, result: res_str });
                                }
                            }
                            LiveServerEvent::Closed(msg) => {
                                active_live_tx = None;
                                if let Some(m) = active_mic.take() { m.stop_and_flush(); }
                                emit(UiEvent::MicState(false));
                                emit(UiEvent::Status { text: msg, wave: WaveMode::Idle });
                            }
                        }
                    }

                    _ = live_video_tick.tick(), if active_live_tx.is_some() => {
                        let c = cfg.lock().await.clone();
                        let mons = glide_core::system::enum_monitors();
                        let mon = mons.get(c.screen_index).copied().unwrap_or(mons[0]);
                        if let Ok(b64) = glide_core::system::capture_monitor_jpeg_raw_b64(mon, 60) {
                            if let Some(ref ltx) = active_live_tx {
                                let _ = ltx.send(LiveClientInput::VideoJpegB64(b64));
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
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_prompt_task(
    prompt: String,
    cfg: &Arc<Mutex<AppConfig>>,
    http: &reqwest::Client,
    llama: &Arc<Mutex<LlamaManager>>,
    uia: &Arc<Mutex<UiaClient>>,
    history: &Arc<Mutex<Vec<ChatMessage>>>,
    workflows: &Arc<Mutex<WorkflowStore>>,
    numbers: &Arc<Mutex<NumberOverlayState>>,
    overlay: &OverlayHandle,
    last_target: &Arc<AtomicU64>,
    cancel: &Arc<AtomicBool>,
    ui_tx: &std::sync::mpsc::Sender<UiEvent>,
    repaint: &Arc<dyn Fn() + Send + Sync>,
) {
    let cfg_c = cfg.clone();
    let http_c = http.clone();
    let llama_c = llama.clone();
    let uia_c = uia.clone();
    let hist_c = history.clone();
    let wf_c = workflows.clone();
    let num_c = numbers.clone();
    let ov_c = overlay.clone();
    let tgt_c = last_target.clone();
    let cancel_c = cancel.clone();
    let ui_c = ui_tx.clone();
    let rp = repaint.clone();
    tokio::spawn(async move {
        handle_user_prompt(
            prompt, cfg_c, http_c, llama_c, uia_c, hist_c, wf_c, num_c, ov_c, tgt_c, cancel_c,
            ui_c, rp,
        )
        .await;
    });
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
        return Err("No interactive controls found in the active window.".to_string());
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
        return Err("Could not place non-overlapping number badges on this window.".to_string());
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
    {
        let mut st = numbers.lock().await;
        st.active = true;
        st.targets = targets;
        st.mon = Some(mon);
    }
    overlay.show(mon, badges, Vec::new(), false);
    let _ = ui_tx.send(UiEvent::NumbersActive(count));
    (repaint)();
    Ok(format!("Showing {count} numbered controls. Say or type “click <n>” / “klicka <n>”."))
}

#[allow(clippy::too_many_arguments)]
async fn handle_user_prompt(
    prompt: String,
    cfg_arc: Arc<Mutex<AppConfig>>,
    http: reqwest::Client,
    llama: Arc<Mutex<LlamaManager>>,
    uia: Arc<Mutex<UiaClient>>,
    history_arc: Arc<Mutex<Vec<ChatMessage>>>,
    workflows_arc: Arc<Mutex<WorkflowStore>>,
    numbers_arc: Arc<Mutex<NumberOverlayState>>,
    overlay: OverlayHandle,
    last_target: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    ui_tx: std::sync::mpsc::Sender<UiEvent>,
    repaint: Arc<dyn Fn() + Send + Sync>,
) {
    let emit = |ev: UiEvent| {
        let _ = ui_tx.send(ev);
        (repaint)();
    };

    let cfg = cfg_arc.lock().await.clone();
    emit(UiEvent::ReplyReset);

    // 1. Built-in self-check command (local)
    let lower = prompt.trim().to_lowercase();
    if matches!(
        lower.as_str(),
        "check my computer" | "kolla min dator" | "diagnostics" | "status"
    ) {
        let report = run_diagnostics(&cfg_arc, &uia).await;
        emit(UiEvent::ReplyComplete(report));
        emit(UiEvent::Status {
            text: "Ready".into(),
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
                emit(UiEvent::ReplyComplete("Hid numbered controls.".into()));
            }
            NumberCmd::Index(idx) => {
                let target_opt = {
                    let st = numbers_arc.lock().await;
                    if st.active && idx >= 1 && (idx as usize) <= st.targets.len() {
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
                    )
                    .await
                    {
                        Ok(msg) => emit(UiEvent::ReplyComplete(format!(
                            "Clicked #{idx} ({}) — {msg}",
                            if ctrl.name.is_empty() { &ctrl.role } else { &ctrl.name }
                        ))),
                        Err(e) => emit(UiEvent::Error(e)),
                    }
                } else {
                    emit(UiEvent::Error(
                        "Say “show numbers” / “visa nummer” first, then pick a visible number."
                            .to_string(),
                    ));
                }
            }
        }
        emit(UiEvent::Status {
            text: "Ready".into(),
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
        )
        .await;
        match res {
            Ok(msg) => emit(UiEvent::ReplyComplete(msg)),
            Err(e) => emit(UiEvent::Error(e)),
        }
        emit(UiEvent::Status {
            text: "Ready".into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    // 4. Local fast-path commands (EN & SV) — ZERO model/network calls!
    if let Some(local_step) =
        glide_core::commands::parse_local_with_options(&prompt, cfg.language.code(), cfg.allow_all)
    {
        emit(UiEvent::Status {
            text: "Running local command…".into(),
            wave: WaveMode::Acting,
        });
        let step = step_out_to_step(local_step);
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
        )
        .await
        {
            Ok(summary) => {
                let mons = glide_core::system::enum_monitors();
                let mut c = cfg_arc.lock().await;
                let idx = c.screen_index.min(mons.len().saturating_sub(1));
                c.screen_index = idx;
                emit(UiEvent::MonitorsUpdated(mons, idx));
                emit(UiEvent::ReplyComplete(summary));
            }
            Err(e) => emit(UiEvent::Error(e)),
        }
        emit(UiEvent::Status {
            text: "Ready".into(),
            wave: WaveMode::Idle,
        });
        return;
    }

    // 5. AI Desktop Agent loop (up to 6 turns)
    let local_llama_url = if cfg.provider == Provider::Here {
        emit(UiEvent::Status {
            text: "Starting local llama-server…".into(),
            wave: WaveMode::Thinking,
        });
        match llama.lock().await.ensure_started(&cfg.local_model_path).await {
            Ok(u) => Some(u),
            Err(e) => {
                emit(UiEvent::Error(e));
                emit(UiEvent::Status {
                    text: "Ready".into(),
                    wave: WaveMode::Idle,
                });
                return;
            }
        }
    } else {
        None
    };

    let follow_up_only = glide_core::conversation::is_conversation_followup(&prompt);

    for turn in 0..6 {
        if cancel.load(Ordering::SeqCst) {
            overlay.clear();
            emit(UiEvent::Status {
                text: "Stopped.".into(),
                wave: WaveMode::Idle,
            });
            return;
        }

        let mons = glide_core::system::enum_monitors();
        let mon = mons.get(cfg.screen_index).copied().unwrap_or(mons[0]);

        let screenshot = if follow_up_only && turn == 0 {
            None
        } else {
            glide_core::system::capture_monitor_jpeg(mon, 74).ok()
        };

        let user_msg = if turn == 0 {
            ChatMessage {
                role: "user".into(),
                text: prompt.clone(),
                image_data_url: screenshot,
            }
        } else {
            ChatMessage {
                role: "user".into(),
                text: "Here is the updated screen after the previous desktop step. Continue if needed, or reply concisely that it is done.".into(),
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
            text: format!("Thinking ({})…", cfg.provider.label()),
            wave: WaveMode::Thinking,
        });

        let sys_prompt = build_system_prompt(
            &cfg,
            &format!("Screen {} ({}×{})", mon.index + 1, mon.width, mon.height),
        );

        let ui_stream = ui_tx.clone();
        let rp_stream = repaint.clone();
        let result = call_provider(
            &http,
            &cfg,
            local_llama_url.as_deref(),
            &sys_prompt,
            &snapshot_hist,
            move |delta| {
                let _ = ui_stream.send(UiEvent::ReplyDelta(delta.to_string()));
                (rp_stream)();
            },
        )
        .await;

        let out = match result {
            Ok(o) => o,
            Err(e) => {
                overlay.clear();
                emit(UiEvent::Error(e));
                emit(UiEvent::Status {
                    text: "Ready".into(),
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
            overlay.clear();
            emit(UiEvent::ReplyComplete(out.text));
            emit(UiEvent::Status {
                text: "Ready".into(),
                wave: WaveMode::Idle,
            });
            return;
        }

        // Execute the model's desktop batch with full validation, UIA probing, approval, and pixel guards!
        emit(UiEvent::Status {
            text: "Checking actions…".into(),
            wave: WaveMode::Acting,
        });
        match execute_validated_batch(
            out.steps,
            &cfg,
            BatchOrigin::Model,
            &uia,
            &overlay,
            &last_target,
            &cancel,
            &ui_tx,
            &repaint,
        )
        .await
        {
            Ok(summary) => {
                history_arc.lock().await.push(ChatMessage {
                    role: "assistant".into(),
                    text: format!("[Executed desktop actions: {summary}]"),
                    image_data_url: None,
                });
                tokio::time::sleep(std::time::Duration::from_millis(320)).await;
            }
            Err(e) => {
                overlay.clear();
                emit(UiEvent::Error(e));
                emit(UiEvent::Status {
                    text: "Ready".into(),
                    wave: WaveMode::Idle,
                });
                return;
            }
        }
    }

    overlay.clear();
    emit(UiEvent::Status {
        text: "Done".into(),
        wave: WaveMode::Idle,
    });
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

/// Where a batch of desktop steps originated, governing approval rules per PRODUCT.md (ASK-1..12) & SECURITY.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchOrigin {
    /// Direct built-in command typed/spoken by the user ("öppna chrome", "scrolla ner", "skriv hej").
    /// Per SECURITY.md: built-in commands run without a question.
    LocalCommand,
    /// Numbered UIA badge selection ("klicka 7"). Per ASK-11 & SECURITY.md: always asks at every level.
    NumberedClick,
    /// Saved workflow replay ("run workflow <name>"). Per ASK-11 & SECURITY.md: sensitive steps always ask.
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
/// and PRODUCT.md (ASK-11) / SECURITY.md ("When Glide asks first"):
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
) -> Result<String, String> {
    let from_model = origin.is_from_model();
    let allow_all = cfg.allow_all;

    // 1. Validate the ENTIRE batch upfront before touching desktop input!
    glide_core::validate::validate_steps_with_options(&mut steps, from_model, allow_all)
        .map_err(|e| format!("Blocked invalid action batch: {e}"))?;

    // Restore focus to user's target window before probing UIA & taking baseline screenshot
    let needs_target_focus = steps
        .iter()
        .any(|s| !matches!(s.action.as_str(), "open" | "switch_screen" | "wait"));
    if needs_target_focus {
        restore_target_focus(last_target).await;
    }

    let mons = glide_core::system::enum_monitors();
    let mon = mons.get(cfg.screen_index).copied().unwrap_or(mons[0]);

    // When opt-in `allow_all` is enabled, skip UIA probing, baseline capture, and approval prompts completely.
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

        // Capture baseline focus snapshot & baseline screenshot for target stability checks
        baseline_focus = uia.lock().await.focus_snapshot(mon).await.ok().flatten();
        let baseline_win_id = baseline_focus
            .as_ref()
            .and_then(|f| f.window.clone())
            .unwrap_or_default();
        baseline_shot = glide_core::system::capture_monitor_jpeg(mon, 70).ok();

        // 2. Probe click targets with UIA + classify risk for reviewable steps (matching app/controls/guard.js)
        let mut needs_approval = false;
        let mut highest_cost: Option<&'static str> = None;
        let mut approval_items = Vec::with_capacity(steps.len());

        for s in &steps {
            let reviewable = glide_core::controls::needs_review(&s.action, s.text.as_deref());
            let probed_item: Option<UiaControlItem> =
                if matches!(s.action.as_str(), "click" | "double_click" | "right_click") {
                    if let (Some(x), Some(y)) = (s.x, s.y) {
                        let (px, py) = norm_to_screen_px(mon, x, y);
                        uia.lock()
                            .await
                            .probe_at(&baseline_win_id, px, py, mon)
                            .await
                            .ok()
                            .flatten()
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
            approval_items.push(ApprovalItem {
                summary,
                cost_tag: cost.map(str::to_string),
            });
        }

        // 3. Consent gate: pause and wait for explicit human click / Ctrl+Shift+Enter.
        // Per ASK-2 & ASK-4: 24s timeout = DENY; never show the model's own plan description.
        if needs_approval {
            waited_for_approval = true;
            let title = match highest_cost {
                Some("pay") => "Approve payment action?".to_string(),
                Some("delete") => "Approve delete action?".to_string(),
                Some("run") => "Approve run / command action?".to_string(),
                Some("send") => "Approve send / submit action?".to_string(),
                Some("move") => "Approve move / rename action?".to_string(),
                Some("agree") => "Approve agreement / confirmation?".to_string(),
                Some("record") => "Approve screen recording?".to_string(),
                _ => "Approve desktop actions?".to_string(),
            };
            let reason = app_display
                .map(|a| format!("In {}", glide_core::approval::visible(a)))
                .unwrap_or_default();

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
            };
            if !approved || cancel.load(Ordering::SeqCst) {
                return Err("Cancelled — action was not approved.".to_string());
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
    let start_clicks = glide_core::system::clicks_count();
    let start_strokes = glide_core::system::strokes_count();
    let start_hwnd = glide_core::system::active_window();
    let mut done_summaries = Vec::new();
    let mut visual_annotations: Vec<OverlayAnnotation> = Vec::new();
    let mut touched_ui = false;

    for s in &steps {
        // Stop / Esc ALWAYS cancels immediately, even when `allow_all` is enabled!
        if cancel.load(Ordering::SeqCst) {
            overlay.clear();
            return Err("Stopped by user.".to_string());
        }
        if !allow_all {
            if glide_core::system::clicks_count() > start_clicks
                || glide_core::system::strokes_count() > start_strokes
                || glide_core::system::is_user_typing()
            {
                overlay.clear();
                return Err("Paused — you took over mouse or keyboard.".to_string());
            }
            let cur_hwnd = glide_core::system::active_window();
            if start_hwnd != 0
                && cur_hwnd != 0
                && cur_hwnd != start_hwnd
                && !matches!(
                    s.action.as_str(),
                    "open" | "switch_screen" | "label" | "box" | "line"
                )
                && !done_summaries.is_empty()
            {
                overlay.clear();
                return Err("Stopped — active window changed unexpectedly.".to_string());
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
                                "Stopped — the focused window or input field changed before typing."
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
                                "Stopped — the click target on screen changed while waiting for approval."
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
                glide_core::system::open_known_app_with_options(name, allow_all)?;
                touched_ui = true;
                done_summaries.push(format!("Opened {name}"));
            }
            "click" | "double_click" | "right_click" => {
                let (px, py) = if let (Some(x), Some(y)) = (s.x, s.y) {
                    norm_to_screen_px(mon, x, y)
                } else {
                    glide_core::system::cursor_pixels().map_err(|e| e.to_string())?
                };
                let right = s.action == "right_click";
                let count = if s.action == "double_click" { 2 } else { 1 };
                glide_core::system::send_click(px, py, right, count).map_err(|e| e.to_string())?;
                touched_ui = true;
                done_summaries.push(format!("{} at ({px},{py})", s.action));
            }
            "move" => {
                let (px, py) = norm_to_screen_px(mon, s.x.unwrap_or(500.0), s.y.unwrap_or(500.0));
                glide_core::system::move_cursor(px, py).map_err(|e| e.to_string())?;
                done_summaries.push(format!("Moved cursor to ({px},{py})"));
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
                    done_summaries.push(format!("Scrolled {dy}"));
                } else {
                    done_summaries.push(format!("Scrolled {dy} (page may be at limit)"));
                }
            }
            "press" => {
                let chord = s.text.as_deref().unwrap_or("");
                glide_core::system::send_chord(chord).map_err(|e| e.to_string())?;
                touched_ui = true;
                done_summaries.push(format!("Pressed {}", glide_core::approval::key_names(chord)));
            }
            "type" => {
                let txt = s.text.as_deref().unwrap_or("");
                for ch in txt.chars() {
                    if cancel.load(Ordering::SeqCst)
                        || (!allow_all && glide_core::system::is_user_typing())
                    {
                        overlay.clear();
                        return Err("Stopped while typing.".to_string());
                    }
                    glide_core::system::send_type_char(ch).map_err(|e| e.to_string())?;
                    tokio::time::sleep(std::time::Duration::from_millis(6)).await;
                }
                touched_ui = true;
                done_summaries.push(format!("Typed {} chars", txt.chars().count()));
            }
            "copy_region" => {
                let rx = s.x.unwrap_or(0.0);
                let ry = s.y.unwrap_or(0.0);
                let rw = s.w.unwrap_or(1000.0);
                let rh = s.h.unwrap_or(1000.0);
                glide_core::system::copy_region_to_clipboard(mon, rx, ry, rw, rh)
                    .map_err(|e| e.to_string())?;
                done_summaries.push("Copied screen region to clipboard".into());
            }
            "label" => {
                visual_annotations.push(OverlayAnnotation::Label {
                    x: s.x.unwrap_or(500.0),
                    y: s.y.unwrap_or(400.0),
                    text: s.text.clone().unwrap_or_default(),
                });
                overlay.show(mon, Vec::new(), visual_annotations.clone(), from_model);
                done_summaries.push("Placed screen label".into());
            }
            "box" => {
                visual_annotations.push(OverlayAnnotation::Box {
                    x: s.x.unwrap_or(0.0),
                    y: s.y.unwrap_or(0.0),
                    w: s.w.unwrap_or(100.0),
                    h: s.h.unwrap_or(100.0),
                });
                overlay.show(mon, Vec::new(), visual_annotations.clone(), from_model);
                done_summaries.push("Highlighted screen box".into());
            }
            "line" => {
                visual_annotations.push(OverlayAnnotation::Line {
                    x: s.x.unwrap_or(0.0),
                    y: s.y.unwrap_or(0.0),
                    w: s.w.unwrap_or(100.0),
                    h: s.h.unwrap_or(100.0),
                });
                overlay.show(mon, Vec::new(), visual_annotations.clone(), from_model);
                done_summaries.push("Drew screen pointer line".into());
            }
            "switch_screen" => {
                let target = if let Some(n) = s.screen {
                    ((n - 1).max(0) as usize).min(mons.len().saturating_sub(1))
                } else {
                    (cfg.screen_index + 1) % mons.len().max(1)
                };
                let _ = ui_tx.send(UiEvent::MonitorsUpdated(mons.clone(), target));
                (repaint)();
                done_summaries.push(format!("Switched to Screen {}", target + 1));
            }
            "wait" => {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                done_summaries.push("Waited 0.5s".into());
            }
            other => {
                done_summaries.push(format!("Skipped {other}"));
            }
        }

        tokio::time::sleep(std::time::Duration::from_millis(45)).await;
    }

    // If visual annotations were shown, auto-clear them after 4 seconds (unless cancelled sooner)
    if !visual_annotations.is_empty() {
        let ov_clear = overlay.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            ov_clear.clear();
        });
    } else if from_model {
        overlay.clear();
    }

    Ok(done_summaries.join(" → "))
}

fn norm_to_screen_px(mon: MonitorRect, x: f64, y: f64) -> (i32, i32) {
    let px = mon.x + ((mon.width as f64) * x / 1000.0).round() as i32;
    let py = mon.y + ((mon.height as f64) * y / 1000.0).round() as i32;
    (px, py)
}

/// Sanitize every step description via `glide_core::approval::visible` so hidden BiDi/control chars are exposed.
fn describe_step_sanitized(s: &Step) -> String {
    match s.action.as_str() {
        "open" => format!(
            "Open app: {}",
            glide_core::approval::visible(s.text.as_deref().unwrap_or(""))
        ),
        "press" => format!(
            "Press keys: {}",
            glide_core::approval::key_names(s.text.as_deref().unwrap_or(""))
        ),
        "type" => format!(
            "Type: “{}”",
            glide_core::approval::visible(s.text.as_deref().unwrap_or(""))
        ),
        "click" => format!(
            "Click at ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0)
        ),
        "double_click" => format!(
            "Double-click at ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0)
        ),
        "right_click" => format!(
            "Right-click at ({:.0}, {:.0})",
            s.x.unwrap_or(0.0),
            s.y.unwrap_or(0.0)
        ),
        "scroll" => format!("Scroll ({:.0})", s.dy.unwrap_or(0.0)),
        "copy_region" => "Copy screen region to clipboard".to_string(),
        "switch_screen" => format!("Switch screen ({})", s.screen.unwrap_or(1)),
        "label" => format!(
            "Label: {}",
            glide_core::approval::visible(s.text.as_deref().unwrap_or(""))
        ),
        "box" => "Highlight region on screen".to_string(),
        "line" => "Point on screen".to_string(),
        other => format!("Action: {}", glide_core::approval::visible(other)),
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
) -> Result<String, String> {
    let lower = glide_core::commands::without_command_prefix(prompt.trim()).to_lowercase();
    if lower.starts_with("list workflows") {
        let s = store.lock().await;
        if s.items.is_empty() {
            return Ok("No saved workflows yet.".to_string());
        }
        let names: Vec<&str> = s.items.keys().map(String::as_str).collect();
        return Ok(format!("Saved workflows: {}", names.join(", ")));
    }
    if let Some(name) = lower.strip_prefix("delete workflow ") {
        let key = name.trim();
        let mut s = store.lock().await;
        if s.items.remove(key).is_some() {
            let _ = s.save();
            return Ok(format!("Deleted workflow “{key}”."));
        }
        return Err(format!("Workflow “{key}” not found."));
    }
    if let Some(name) = lower.strip_prefix("run workflow ") {
        let key = name.trim();
        let steps = store.lock().await.items.get(key).cloned();
        if let Some(steps) = steps {
            return execute_validated_batch(
                steps,
                cfg,
                BatchOrigin::Workflow,
                uia,
                overlay,
                last_target,
                cancel,
                ui_tx,
                repaint,
            )
            .await;
        }
        return Err(format!("Workflow “{key}” not found."));
    }
    Ok("Workflow commands: `list workflows`, `run workflow <name>`, `delete workflow <name>`."
        .to_string())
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
    let llama_ok = LlamaManager::is_bundled();
    let mics = crate::audio_io::list_input_devices().len();

    format!(
        "Glide {} Pure-Rust Self-Check:\n\
         • Runtime: 100% Native Rust (Zero Electron / Zero Node.js / Zero WebView)\n\
         • Displays detected: {} ({})\n\
         • GDI Screen Capture: {}\n\
         • Transparent Win32 Overlay: Ready (click-through + capture-excluded)\n\
         • Windows DPAPI Key Encryption: {}\n\
         • UI Automation Helper (glide-uia.exe): {}\n\
         • Microphones detected (WASAPI): {}\n\
         • Local Offline Speech (whisper-server.exe): {}\n\
         • Local LLM Runtime (llama-server.exe): {}\n\
         • Active Provider: {} (key configured: {})",
        env!("CARGO_PKG_VERSION"),
        mons.len(),
        mons.iter()
            .map(|m| format!("{}×{}", m.width, m.height))
            .collect::<Vec<_>>()
            .join(", "),
        if capture_ok { "OK" } else { "Failed" },
        if dpapi_ok { "OK" } else { "Failed" },
        if uia_ok { "OK" } else { "Not found" },
        mics,
        if whisper_ok { "Bundled" } else { "Missing" },
        if llama_ok { "Bundled" } else { "Missing" },
        cfg.provider.label(),
        if cfg.has_key_for(cfg.provider) { "Yes" } else { "No" }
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

        // 2. ReviewMode::Never turns off questions for Model actions (matches guard.js line 190 & SECURITY.md)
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

        // 5. Local built-in commands run without a question (SECURITY.md)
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
