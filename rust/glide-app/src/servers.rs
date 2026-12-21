//! Pure-Rust managers for isolated local helper processes:
//! - `glide-uia.exe` (pure-Rust Win32 COM UI Automation helper)
//! - `whisper-server.exe` / `whisper-server-compat.exe` (local offline STT)
//! - `llama-server.exe` (optional on-device LLM server)
//!
//! Security invariants (`SECURITY.md`):
//! - Loopback-only (`127.0.0.1:<random>`) with random 16-byte secret URL prefix for Whisper.
//! - Strip all `*_API_KEY` / `OPENAI_*` / `GEMINI_*` / `ANTHROPIC_*` env vars from child processes.
//! - `CREATE_NO_WINDOW` so child servers never flash console windows.

use rand::RngCore;
use serde::Deserialize;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn random_hex_16() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    let mut s = String::with_capacity(32);
    for byte in b {
        use std::fmt::Write;
        let _ = write!(s, "{byte:02x}");
    }
    s
}

fn free_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Could not bind loopback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Could not read loopback port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

fn scrub_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars() {
        let up = k.to_ascii_uppercase();
        if up.ends_with("_API_KEY")
            || up.starts_with("OPENAI_")
            || up.starts_with("GEMINI_")
            || up.starts_with("DEEPSEEK_")
            || up.starts_with("OPENROUTER_")
            || up.starts_with("ANTHROPIC_")
            || up.starts_with("GLIDE_CUSTOM_")
            || up.starts_with("AI_GATEWAY_")
        {
            cmd.env_remove(&k);
        }
    }
}

/// Resolve a bundled binary or model file next to `Glide.exe`, or fall back to workspace paths in dev.
pub fn find_bundled_file(rel_paths: &[&str]) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        roots.push(dir.clone());
        if let Some(p1) = dir.parent() {
            roots.push(p1.to_path_buf());
            if let Some(p2) = p1.parent() {
                roots.push(p2.to_path_buf());
                if let Some(p3) = p2.parent() {
                    roots.push(p3.to_path_buf());
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }

    for root in roots {
        for rel in rel_paths {
            let candidate = root.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// ============================================================================
// Whisper Local Speech-to-Text Server Manager
// ============================================================================

pub struct WhisperManager {
    child: Option<Child>,
    base_url: Option<String>,
    loaded_model_id: String,
    http: reqwest::Client,
}

impl WhisperManager {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            child: None,
            base_url: None,
            loaded_model_id: String::new(),
            http,
        }
    }

    pub fn is_bundled() -> bool {
        Self::find_binaries("base-q5_1").is_some()
    }

    fn find_binaries(model_id: &str) -> Option<(PathBuf, Option<PathBuf>, PathBuf, String)> {
        let main_bin = find_bundled_file(&[
            "whisper/whisper-server.exe",
            "vendor/whisper/win-x64/whisper-server.exe",
        ])?;
        let compat_bin = find_bundled_file(&[
            "whisper/whisper-server-compat.exe",
            "vendor/whisper/win-x64/whisper-server-compat.exe",
        ]);
        // Use selected downloaded model if present & exact expected size; else fall back to bundled base.
        if let Some(spec) = crate::config::find_whisper_spec(model_id) {
            if !spec.bundled && crate::config::AppConfig::is_whisper_model_downloaded(spec.id) {
                let p = crate::config::AppConfig::downloaded_whisper_path(spec);
                return Some((main_bin, compat_bin, p, spec.id.to_string()));
            }
        }
        let model = find_bundled_file(&[
            "whisper/ggml-base-q5_1.bin",
            "vendor/whisper/win-x64/ggml-base-q5_1.bin",
        ])?;
        Some((main_bin, compat_bin, model, "base-q5_1".to_string()))
    }

    pub async fn ensure_started_for(&mut self, model_id: &str) -> Result<String, String> {
        let desired_id = if crate::config::AppConfig::is_whisper_model_downloaded(model_id) {
            model_id
        } else {
            "base-q5_1"
        };
        if self.loaded_model_id == desired_id {
            if let (Some(ref url), Some(ref mut ch)) = (&self.base_url, &mut self.child) {
                if matches!(ch.try_wait(), Ok(None)) {
                    return Ok(url.clone());
                }
            }
        }
        self.stop().await;

        let (main_bin, compat_bin, model, resolved_id) = Self::find_binaries(desired_id)
            .ok_or_else(|| "Bundled local Whisper server or model not found.".to_string())?;

        // Try AVX2 primary binary first, fall back to compat binary if startup fails.
        let res = match self.spawn_whisper(&main_bin, &model).await {
            Ok(url) => Ok(url),
            Err(first_err) => {
                if let Some(compat) = compat_bin {
                    self.spawn_whisper(&compat, &model).await.map_err(|e2| {
                        format!("Whisper failed ({first_err}); compat also failed ({e2})")
                    })
                } else {
                    Err(first_err)
                }
            }
        };
        if res.is_ok() {
            self.loaded_model_id = resolved_id;
        }
        res
    }

    async fn spawn_whisper(&mut self, bin: &Path, model: &Path) -> Result<String, String> {
        let port = free_loopback_port()?;
        let secret = random_hex_16();
        let prefix = format!("/{secret}");

        let mut cmd = Command::new(bin);
        cmd.args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--model",
            &model.to_string_lossy(),
            "--request-path",
            &prefix,
            "--threads",
            "4",
            "--no-timestamps",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        scrub_child_env(&mut cmd);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not start whisper-server: {e}"))?;

        let health_url = format!("http://127.0.0.1:{port}{prefix}/health");
        let base_url = format!("http://127.0.0.1:{port}{prefix}");

        // Poll /health up to 25 seconds (larger Whisper models take longer to load into RAM)
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
        let mut ready = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("whisper-server exited early ({status})"));
            }
            if let Ok(resp) = self.http.get(&health_url).send().await {
                if resp.status().is_success() {
                    ready = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        }

        if !ready {
            let _ = child.kill().await;
            return Err("whisper-server did not become ready in time.".to_string());
        }

        self.child = Some(child);
        self.base_url = Some(base_url.clone());
        Ok(base_url)
    }

    /// Transcribe a mono 16 kHz WAV clip using local `whisper-server.exe` with the chosen model.
    pub async fn transcribe(
        &mut self,
        wav_bytes: Vec<u8>,
        language: &str,
        model_id: &str,
    ) -> Result<String, String> {
        let base = self.ensure_started_for(model_id).await?;
        let url = format!("{base}/inference");

        let lang_param = match language {
            "sv" => "sv",
            "en" => "en",
            _ => "auto",
        };

        let file_part = reqwest::multipart::Part::bytes(wav_bytes)
            .file_name("clip.wav")
            .mime_str("audio/wav")
            .map_err(|e| e.to_string())?;

        let form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("response_format", "json")
            .text("language", lang_param.to_string())
            .text("temperature", "0.0");

        let resp = self
            .http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| format!("Whisper request failed: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("Whisper returned HTTP {}", resp.status()));
        }

        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Invalid Whisper JSON: {e}"))?;

        let text = body
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        Ok(text)
    }

    pub async fn stop(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
        }
        self.base_url = None;
        self.loaded_model_id.clear();
    }
}

/// Download a verified Whisper GGML model from Hugging Face with exact byte-size & SHA-256 check.
pub async fn download_whisper_model(
    model_id: &str,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_progress: impl Fn(u64, u64) + Send + Sync,
) -> Result<PathBuf, String> {
    use futures_util::StreamExt;
    use std::io::Write;
    use std::sync::atomic::Ordering;

    let spec = crate::config::find_whisper_spec(model_id)
        .ok_or_else(|| "Unknown Whisper model.".to_string())?;
    if spec.bundled {
        return Err("Base model is already built in.".to_string());
    }
    if !spec.download_url.starts_with("https://huggingface.co/") {
        return Err("Refused non-Hugging Face download URL.".to_string());
    }

    let dest = crate::config::AppConfig::downloaded_whisper_path(spec);
    let part = dest.with_extension("bin.part");
    if dest.is_file() && std::fs::metadata(&dest).is_ok_and(|m| m.len() == spec.expected_bytes) {
        return Ok(dest);
    }

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let resp = client
        .get(spec.download_url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }

    let file = std::fs::File::create(&part)
        .map_err(|e| format!("Could not create temp model file: {e}"))?;
    let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);

    let mut downloaded: u64 = 0;
    let mut last_reported: u64 = 0;
    let mut stream = resp.bytes_stream();
    on_progress(0, spec.expected_bytes);

    while let Some(chunk_res) = stream.next().await {
        if cancel.load(Ordering::SeqCst) {
            drop(writer);
            let _ = std::fs::remove_file(&part);
            return Err("Download cancelled.".to_string());
        }
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                drop(writer);
                let _ = std::fs::remove_file(&part);
                return Err(format!("Download interrupted: {e}"));
            }
        };
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if downloaded > spec.expected_bytes {
            drop(writer);
            let _ = std::fs::remove_file(&part);
            return Err("Downloaded file exceeded expected size; discarded.".to_string());
        }
        if let Err(e) = writer.write_all(&chunk) {
            drop(writer);
            let _ = std::fs::remove_file(&part);
            return Err(format!("Disk write failed: {e}"));
        }
        if downloaded.saturating_sub(last_reported) >= 512 * 1024 || downloaded == spec.expected_bytes {
            last_reported = downloaded;
            on_progress(downloaded, spec.expected_bytes);
        }
    }

    if let Err(e) = writer.flush() {
        drop(writer);
        let _ = std::fs::remove_file(&part);
        return Err(format!("Disk flush failed: {e}"));
    }
    drop(writer);

    if downloaded != spec.expected_bytes {
        let _ = std::fs::remove_file(&part);
        return Err("Incomplete download; discarded partial file.".to_string());
    }

    // Verify exact SHA-256 digest on a blocking thread before promoting `.part` -> `.bin`
    let part_str = part.to_string_lossy().to_string();
    let hash_hex = tokio::task::spawn_blocking(move || {
        glide_core::input_guard::hash_file(&part_str, "sha256", "hex")
    })
    .await
    .map_err(|e| format!("Hash task failed: {e}"))?
    .map_err(|e| format!("SHA-256 verification failed: {e}"))?;

    if !hash_hex.eq_ignore_ascii_case(spec.sha256) {
        let _ = std::fs::remove_file(&part);
        return Err("SHA-256 mismatch — downloaded file was deleted for safety.".to_string());
    }

    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&part, &dest)
        .map_err(|e| format!("Could not save verified model file: {e}"))?;

    Ok(dest)
}

// ============================================================================
// Local llama-server Manager (for Provider::Here)
// ============================================================================

pub struct LlamaManager {
    child: Option<Child>,
    base_url: Option<String>,
    loaded_model: String,
    http: reqwest::Client,
}

impl LlamaManager {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            child: None,
            base_url: None,
            loaded_model: String::new(),
            http,
        }
    }

    pub fn is_bundled() -> bool {
        find_bundled_file(&[
            "llama/llama-server.exe",
            "vendor/llama/win-x64/llama-server.exe",
        ])
        .is_some()
    }

    pub async fn ensure_started(&mut self, model_path: &str) -> Result<String, String> {
        let model_path = model_path.trim();
        if model_path.is_empty() || !Path::new(model_path).is_file() {
            return Err(
                "Choose a local GGUF model file in Settings before using on-device llama-server."
                    .to_string(),
            );
        }
        if self.loaded_model == model_path {
            if let (Some(ref url), Some(ref mut ch)) = (&self.base_url, &mut self.child) {
                if matches!(ch.try_wait(), Ok(None)) {
                    return Ok(url.clone());
                }
            }
        }
        self.stop().await;

        let bin = find_bundled_file(&[
            "llama/llama-server.exe",
            "vendor/llama/win-x64/llama-server.exe",
        ])
        .ok_or_else(|| "Bundled llama-server.exe not found.".to_string())?;

        let port = free_loopback_port()?;
        let mut cmd = Command::new(bin);
        cmd.args([
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--model",
            model_path,
            "--ctx-size",
            "8192",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        scrub_child_env(&mut cmd);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not start llama-server: {e}"))?;

        let health_url = format!("http://127.0.0.1:{port}/health");
        let base_url = format!("http://127.0.0.1:{port}/v1");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut ready = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("llama-server exited early ({status})"));
            }
            if let Ok(resp) = self.http.get(&health_url).send().await {
                if resp.status().is_success() {
                    ready = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        if !ready {
            let _ = child.kill().await;
            return Err("llama-server did not finish loading in time.".to_string());
        }

        self.child = Some(child);
        self.base_url = Some(base_url.clone());
        self.loaded_model = model_path.to_string();
        Ok(base_url)
    }

    pub async fn stop(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
        }
        self.base_url = None;
        self.loaded_model.clear();
    }
}

// ============================================================================
// Pure-Rust COM UI Automation Child Client (`glide-uia.exe`)
// Exact JSON-lines follow protocol matching `rust/glide-uia/src/main.rs`.
// ============================================================================

#[derive(Debug, Clone)]
pub struct UiaControlItem {
    pub id: String,
    pub name: String,
    pub role: String,
    /// Normalized 0..1000 coordinates relative to the active monitor
    pub left: f64,
    pub top: f64,
    pub w: f64,
    pub h: f64,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Deserialize)]
struct RawUiaControl {
    #[serde(default)]
    id: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    width: f64,
    #[serde(default)]
    height: f64,
}

#[derive(Debug, Deserialize)]
struct RawUiaPlace {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default)]
    width: f64,
    #[serde(default)]
    height: f64,
}

#[derive(Debug, Deserialize)]
struct RawUiaFocus {
    #[serde(default)]
    window: String,
    #[serde(default)]
    frame: Option<RawUiaPlace>,
    #[serde(default)]
    field: Option<RawUiaPlace>,
}

#[derive(Debug, Deserialize)]
struct RawUiaView {
    #[serde(default)]
    window: String,
    #[serde(default)]
    controls: Vec<RawUiaControl>,
}

#[derive(Debug, Deserialize)]
struct RawUiaFollowReply {
    #[serde(default)]
    focus: Option<RawUiaFocus>,
    #[serde(default)]
    view: Option<RawUiaView>,
    #[serde(default)]
    invoked: Option<bool>,
}

pub struct UiaClient {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: u64,
}

impl UiaClient {
    pub fn new() -> Self {
        Self {
            child: None,
            stdin: None,
            stdout: None,
            next_id: 1,
        }
    }

    pub fn find_binary() -> Option<PathBuf> {
        find_bundled_file(&[
            "glide-uia.exe",
            "rust/target/release/glide-uia.exe",
            "rust/target/debug/glide-uia.exe",
            "target/release/glide-uia.exe",
            "target/debug/glide-uia.exe",
        ])
    }

    async fn ensure_started(&mut self) -> Result<(), String> {
        if let Some(ref mut ch) = self.child {
            if matches!(ch.try_wait(), Ok(None)) && self.stdin.is_some() && self.stdout.is_some() {
                return Ok(());
            }
        }
        self.stop().await;

        let bin = Self::find_binary()
            .ok_or_else(|| "glide-uia.exe helper not found.".to_string())?;

        let mut cmd = Command::new(bin);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        scrub_child_env(&mut cmd);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not start glide-uia.exe: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(BufReader::new);
        self.child = Some(child);
        self.stdin = stdin;
        self.stdout = stdout;
        Ok(())
    }

    async fn send_follow(&mut self, payload: serde_json::Value) -> Result<RawUiaFollowReply, String> {
        self.ensure_started().await?;
        let line = format!("{}\n", serde_json::to_string(&payload).unwrap_or_default());
        if let Some(ref mut stdin) = self.stdin {
            stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("UIA write failed: {e}"))?;
            stdin.flush().await.map_err(|e| format!("UIA flush failed: {e}"))?;
        }
        let mut out = String::new();
        if let Some(ref mut reader) = self.stdout {
            let n = tokio::time::timeout(std::time::Duration::from_secs(3), reader.read_line(&mut out))
                .await
                .map_err(|_| "UIA helper timed out.".to_string())?
                .map_err(|e| format!("UIA read failed: {e}"))?;
            if n == 0 {
                self.stop().await;
                return Err("UIA helper closed stream.".to_string());
            }
        }
        serde_json::from_str(out.trim()).map_err(|e| format!("UIA JSON parse error: {e}"))
    }

    fn normalize_box(p: &RawUiaPlace, mon: glide_core::system::MonitorRect) -> glide_core::bounds::BoxRect {
        let mw = mon.width.max(1) as f64;
        let mh = mon.height.max(1) as f64;
        glide_core::bounds::BoxRect {
            x: ((p.x - mon.x as f64) * 1000.0) / mw,
            y: ((p.y - mon.y as f64) * 1000.0) / mh,
            w: (p.width * 1000.0) / mw,
            h: (p.height * 1000.0) / mh,
        }
    }

    fn convert_control(c: RawUiaControl, mon: glide_core::system::MonitorRect) -> UiaControlItem {
        let mw = mon.width.max(1) as f64;
        let mh = mon.height.max(1) as f64;
        let left = ((c.x - mon.x as f64) * 1000.0) / mw;
        let top = ((c.y - mon.y as f64) * 1000.0) / mh;
        let w = (c.width * 1000.0) / mw;
        let h = (c.height * 1000.0) / mh;
        UiaControlItem {
            id: c.id,
            name: glide_core::controls::clean_name(&c.name),
            role: c.role,
            left,
            top,
            w,
            h,
            x: left + w * 0.5,
            y: top + h * 0.5,
        }
    }

    /// Fetch the active window & focused input field geometry (used by `guard_key_area`).
    pub async fn focus_snapshot(
        &mut self,
        mon: glide_core::system::MonitorRect,
    ) -> Result<Option<glide_core::bounds::FocusSnapshot>, String> {
        let id = self.next_id;
        self.next_id += 1;
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
                "id": id,
                "self": std::process::id(),
            }))
            .await?;
        Ok(reply.focus.map(|f| glide_core::bounds::FocusSnapshot {
            window: if f.window.is_empty() { None } else { Some(f.window) },
            frame: f.frame.as_ref().map(|p| Self::normalize_box(p, mon)),
            field: f.field.as_ref().map(|p| glide_core::bounds::FocusField {
                id: p.id.clone(),
                rect: Self::normalize_box(p, mon),
            }),
        }))
    }

    /// List accessible interactive controls on the active window (normalized to `mon`).
    pub async fn list_controls(
        &mut self,
        mon: glide_core::system::MonitorRect,
    ) -> Result<(String, Vec<UiaControlItem>), String> {
        let id = self.next_id;
        self.next_id += 1;
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
                "id": id,
                "self": std::process::id(),
                "named": true,
            }))
            .await?;
        let Some(view) = reply.view else {
            return Ok((String::new(), Vec::new()));
        };
        let items = view
            .controls
            .into_iter()
            .map(|c| Self::convert_control(c, mon))
            .filter(|c| c.w > 0.5 && c.h > 0.5 && c.x >= 0.0 && c.x <= 1000.0 && c.y >= 0.0 && c.y <= 1000.0)
            .collect();
        Ok((view.window, items))
    }

    /// Probe the exact UIA control under desktop pixel coordinates `(px_x, px_y)` on `window_id`.
    pub async fn probe_at(
        &mut self,
        window_id: &str,
        px_x: i32,
        px_y: i32,
        mon: glide_core::system::MonitorRect,
    ) -> Result<Option<UiaControlItem>, String> {
        if window_id.is_empty() {
            return Ok(None);
        }
        let id = self.next_id;
        self.next_id += 1;
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
                "id": id,
                "self": std::process::id(),
                "window": window_id,
                "x": px_x,
                "y": px_y,
            }))
            .await?;
        Ok(reply
            .view
            .and_then(|v| v.controls.into_iter().next())
            .map(|c| Self::convert_control(c, mon)))
    }

    /// Invoke a verified UIA control directly via COM `InvokePattern` / `SelectionItemPattern` / `TogglePattern`.
    pub async fn invoke_at(
        &mut self,
        window_id: &str,
        control_id: &str,
        px_x: i32,
        px_y: i32,
    ) -> Result<bool, String> {
        if window_id.is_empty() || control_id.is_empty() {
            return Ok(false);
        }
        let id = self.next_id;
        self.next_id += 1;
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
                "id": id,
                "self": std::process::id(),
                "window": window_id,
                "x": px_x,
                "y": px_y,
                "invoke": true,
                "target_id": control_id,
            }))
            .await?;
        Ok(reply.invoked.unwrap_or(false))
    }

    pub async fn stop(&mut self) {
        self.stdin = None;
        self.stdout = None;
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
        }
    }
}
