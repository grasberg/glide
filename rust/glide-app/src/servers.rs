//! Pure-Rust managers for isolated local helper processes:
//! - `glide-uia.exe` (pure-Rust Win32 COM UI Automation helper)
//! - `whisper-server.exe` / `whisper-server-compat.exe` (local offline STT)
//!
//! Security invariants (see “Helper processes” in CLAUDE.md):
//! - Loopback-only (`127.0.0.1:<random>`) with random 16-byte secret URL prefix for Whisper.
//! - Strip all `*_API_KEY` / `OPENAI_*` / `GEMINI_*` / `ANTHROPIC_*` env vars from child processes.
//! - `CREATE_NO_WINDOW` so child servers never flash console windows.

use glide_core::lang::t;
use glide_core::tf;
use rand::RngCore;
use serde::Deserialize;
use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Process-wide Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
/// Keeping this handle open for the lifetime of `Glide.exe` guarantees that Windows
/// terminates `whisper-server.exe` and `glide-uia.exe` even if Glide crashes or is killed.
#[cfg(windows)]
fn child_job() -> Option<windows_sys::Win32::Foundation::HANDLE> {
    use std::mem::{size_of, zeroed};
    use std::ptr;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    static JOB: OnceLock<Option<isize>> = OnceLock::new();
    JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(ptr::null(), ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            CloseHandle(job);
            return None;
        }
        Some(job as isize)
    })
    .map(|h| h as windows_sys::Win32::Foundation::HANDLE)
}

#[cfg(windows)]
fn assign_to_job(child: &Child) {
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    let (Some(job), Some(proc_handle)) = (child_job(), child.raw_handle()) else {
        return;
    };
    unsafe {
        let _ = AssignProcessToJobObject(job, proc_handle as windows_sys::Win32::Foundation::HANDLE);
    }
}

#[cfg(not(windows))]
fn assign_to_job(_child: &Child) {}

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
        .map_err(|e| tf!("Could not bind loopback port: {e}", "Kunde inte öppna en lokal port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| tf!("Could not read loopback port: {e}", "Kunde inte läsa den lokala porten: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

fn scrub_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        let up = k.to_string_lossy().to_ascii_uppercase();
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

/// Resolve a bundled binary or model file next to `Glide.exe`.
/// Only debug builds walk parent directories or `current_dir()` to locate workspace assets.
pub fn find_bundled_file(rel_paths: &[&str]) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe_dir {
        roots.push(dir.clone());
        #[cfg(debug_assertions)]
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
    #[cfg(debug_assertions)]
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
    http: reqwest::Client,
}

/// Half of the processor for Whisper, and never fewer threads than 4. More than
/// 12 gives nothing.
fn whisper_threads(processors: usize) -> usize {
    (processors / 2).clamp(4, 12)
}

impl WhisperManager {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("failed to build loopback HTTP client");
        Self {
            child: None,
            base_url: None,
            http,
        }
    }

    pub fn is_bundled() -> bool {
        Self::find_binaries().is_some()
    }

    fn find_binaries() -> Option<(PathBuf, Option<PathBuf>, PathBuf)> {
        let dir = find_bundled_file(&[
            "whisper/whisper-server.exe",
            #[cfg(debug_assertions)]
            "vendor/whisper/win-x64/whisper-server.exe",
        ])?
        .parent()?
        .to_path_buf();
        let main_bin = dir.join("whisper-server.exe");
        let model = dir.join("ggml-base-q5_1.bin");
        if !main_bin.is_file() || !model.is_file() {
            return None;
        }
        let compat = dir.join("whisper-server-compat.exe");
        let compat_bin = compat.is_file().then_some(compat);
        Some((main_bin, compat_bin, model))
    }

    pub async fn ensure_started(&mut self) -> Result<String, String> {
        if let (Some(url), Some(ch)) = (&self.base_url, &mut self.child) {
            if matches!(ch.try_wait(), Ok(None)) {
                return Ok(url.clone());
            }
        }
        self.stop().await;

        let (main_bin, compat_bin, model) = Self::find_binaries()
            .ok_or_else(|| t("Bundled local Whisper server or model not found.", "Whisper eller dess modell följer inte med den här installationen.").to_string())?;

        // Try AVX2 primary binary first, fall back to compat binary if startup fails.
        match self.spawn_whisper(&main_bin, &model).await {
            Ok(url) => Ok(url),
            Err(first_err) => {
                if let Some(compat) = compat_bin {
                    self.spawn_whisper(&compat, &model).await.map_err(|e2| {
                        tf!("Whisper failed ({first_err}); compat also failed ({e2})", "Whisper startade inte ({first_err}), inte heller reservversionen ({e2})")
                    })
                } else {
                    Err(first_err)
                }
            }
        }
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
            &whisper_threads(std::thread::available_parallelism().map_or(4, |n| n.get())).to_string(),
            "--no-timestamps",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        scrub_child_env(&mut cmd);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| tf!("Could not start whisper-server: {e}", "Kunde inte starta Whisper: {e}"))?;
        assign_to_job(&child);

        let health_url = format!("http://127.0.0.1:{port}{prefix}/health");
        let base_url = format!("http://127.0.0.1:{port}{prefix}");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
        let mut ready = false;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(tf!("whisper-server exited early ({status})", "Whisper avslutades direkt ({status})"));
            }
            if let Ok(resp) = self
                .http
                .get(&health_url)
                .timeout(std::time::Duration::from_millis(500))
                .send()
                .await
            {
                if resp.status().is_success() {
                    let ok_body = resp
                        .text()
                        .await
                        .ok()
                        .is_some_and(|b| b.contains("\"status\"") || b.contains("\"ok\""));
                    if ok_body {
                        ready = true;
                        break;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }

        if !ready {
            let _ = child.kill().await;
            return Err(t("whisper-server did not become ready in time.", "Whisper blev inte klar i tid.").to_string());
        }

        self.child = Some(child);
        self.base_url = Some(base_url.clone());
        Ok(base_url)
    }

    /// Turn a mono 16 kHz WAV clip into text on this PC.
    pub async fn transcribe(
        &mut self,
        wav_bytes: Vec<u8>,
        language: &str,
        // Words that are likely to come. Empty for none.
        hint: &str,
    ) -> Result<String, String> {
        // A test says the words themselves.
        #[cfg(test)]
        if true {
            return String::from_utf8(wav_bytes).map_err(|why| why.to_string());
        }
        let base = self.ensure_started().await?;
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

        let mut form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("response_format", "json")
            .text("language", lang_param.to_string())
            .text("temperature", "0.0");
        if !hint.is_empty() {
            form = form.text("prompt", hint.to_string());
        }

        let resp = self
            .http
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| tf!("Whisper request failed: {e}", "Whisper svarade inte: {e}"))?;

        if !resp.status().is_success() {
            return Err(tf!("Whisper returned HTTP {}", "Whisper svarade med HTTP {}", resp.status()));
        }

        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| tf!("Invalid Whisper JSON: {e}", "Whisper gav ett svar som inte gick att läsa: {e}"))?;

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
    }
}

// ============================================================================
// Pure-Rust COM UI Automation Child Client (`glide-uia.exe`)
// Exact JSON-lines follow protocol matching `rust/glide-uia/src/main.rs`.
// ============================================================================

#[derive(Debug, Clone)]
pub struct UiaControlItem {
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
    #[serde(default)]
    writes: Option<bool>,
    #[serde(default, rename = "oneLine")]
    one_line: bool,
    #[serde(default)]
    menu: bool,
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
    id: Option<u64>,
    #[serde(default)]
    focus: Option<RawUiaFocus>,
    #[serde(default)]
    view: Option<RawUiaView>,
    #[serde(default)]
    answer: Option<Answer>,
}

/// How the AI points at something, and what for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointed {
    /// In a picture of the whole screen.
    Roughly,
    /// In an enlarged part of it.
    Closely,
    /// To drag it, which only works by the name in a list of files.
    ToDrag,
}

/// What the helper went by when it found something (see `find.rs` in `glide-uia`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    /// It has the name that was asked for.
    Name,
    /// The words can be read there.
    Text,
    /// Its name is only something like the words.
    Like,
    /// It can be clicked and is at the place, and there are no words to go by. For a
    /// field, the words are often only beside it.
    Here,
    /// It has no name. But it's what the AI points at, and in the row that it told.
    Beside,
    /// It can be clicked and is at the place, but it's called something else, or
    /// nothing at all.
    Other,
}

impl How {
    /// The words really are on it, or beside it when nothing can be.
    pub fn is_sure(self) -> bool {
        matches!(self, Self::Name | Self::Text | Self::Beside)
    }
}

/// Where to click for something, and the thing itself, in pixels.
#[derive(Debug, Clone, Deserialize)]
pub struct FoundControl {
    pub how: How,
    pub name: String,
    /// It's in a menu, which often brings up a dialog.
    #[serde(default)]
    pub menu: bool,
    /// What the AI points at is called something else, and it's one of several in a list.
    #[serde(default)]
    pub row: bool,
    /// The app shows it in grey, and a click on it does nothing.
    #[serde(default)]
    pub grey: bool,
    /// Whether it's on, if it's a box to tick, a switch or one of several to choose.
    #[serde(default)]
    pub on: Option<bool>,
    pub x: i32,
    pub y: i32,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl FoundControl {
    pub fn holds(&self, (x, y): (i32, i32)) -> bool {
        (self.left..self.left + self.width).contains(&x) && (self.top..self.top + self.height).contains(&y)
    }
}

/// What came of looking for something.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub found: Option<FoundControl>,
    /// So many things have the name, and nobody can tell which one is meant.
    #[serde(default)]
    pub several: usize,
    /// The words are only in the middle of longer texts, in these places.
    #[serde(default)]
    pub in_a_text: Vec<(i32, i32)>,
    /// The words say that it's the one here, but the place is somewhere else. When something is `found` at the place
    /// all the same, this is what is level with it on the row that they tell.
    #[serde(default)]
    pub near: Option<(i32, i32)>,
    /// Where the words are that tell which one it is, when that is clear.
    #[serde(default)]
    pub mark: Option<(i32, i32)>,
    /// What scrolls at the place, when someone asks what can be seen in it.
    #[serde(default)]
    pub pane: Option<Pane>,
    /// How much of that has nothing to read, in one piece.
    #[serde(default)]
    pub empty: f64,
    /// The app has scrolled to something outside that.
    #[serde(default)]
    pub elsewhere: bool,
    /// Only what can be read counts, and Windows can't read here.
    #[serde(default)]
    pub blind: bool,
    /// The app was too slow to answer, and nothing that can be read there tells.
    #[serde(skip)]
    pub too_slow: bool,
}

/// A list, a page or something else that scrolls up and down.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Pane {
    /// The same for as long as it's there, also when it gets more room. 0 when nobody knows.
    #[serde(default)]
    pub id: u64,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    /// How much of it there is above and below, counted in how much of it that shows.
    pub above: f64,
    pub below: f64,
}

impl Pane {
    /// So little of a list is as good as nothing.
    pub const NOTHING: f64 = 0.01;

    pub fn is_the_same(&self, other: &Pane) -> bool {
        let place = |pane: &Pane| (pane.left, pane.top, pane.width, pane.height);
        if self.id != 0 && other.id != 0 { self.id == other.id } else { place(self) == place(other) }
    }

    pub fn holds(&self, (x, y): (i32, i32)) -> bool {
        (self.left..self.left + self.width).contains(&x) && (self.top..self.top + self.height).contains(&y)
    }

    /// Whether there is more of it: below, or above when `way` is less than zero.
    pub fn goes_on(&self, way: i32) -> bool {
        Self::NOTHING <= if way > 0 { self.below } else { self.above }
    }

    /// How high all of it is, in pixels.
    pub fn height_of_all(&self) -> f64 {
        (self.above + 1.0 + self.below) * f64::from(self.height)
    }

    /// How far down it has been scrolled by `now`, counted in how much of it that shows then.
    pub fn down_to(&self, now: &Pane) -> f64 {
        let down = |pane: &Pane| pane.above * f64::from(pane.height);
        (down(now) - down(self)) / f64::from(now.height.max(1))
    }

    /// The same, whichever way.
    pub fn has_gone(&self, now: &Pane) -> f64 {
        self.down_to(now).abs()
    }
}

/// Whether some words can be seen, and in what.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sight {
    pub words: InSight,
    pub pane: Option<Pane>,
    /// How much of it has nothing to read, in one piece.
    pub empty: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InSight {
    No,
    /// Only in the middle of a longer text.
    InAText,
    There((i32, i32)),
}

/// Whether a name is the words and a number, such as “Inkorg (3)”.
fn only_counts_more(name: &str, words: &str) -> bool {
    let letters = |text: &str| text.chars().filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect::<String>();
    letters(name) == letters(words)
}

/// Whether the words that someone waits for are there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awaited {
    No,
    /// Only in the middle of a longer text.
    InAText,
    /// They are on something that can't be used yet.
    InGrey,
    There,
}

impl Answer {
    /// The same, and in which places if that is known. `None` when the app is too slow to tell.
    fn awaited(&self, words: &str) -> Option<(Awaited, Vec<(i32, i32)>)> {
        let (awaited, places) = match &self.found {
            _ if self.too_slow => return None,
            Some(thing) if thing.how == How::Other => (Awaited::No, Vec::new()),
            Some(thing) => {
                let how = if thing.grey { Awaited::InGrey } else if thing.how == How::Like && !only_counts_more(&thing.name, words) { Awaited::InAText } else { Awaited::There };
                (how, vec![(thing.x, thing.y)])
            }
            None if !self.in_a_text.is_empty() => (Awaited::InAText, self.in_a_text.clone()),
            None => (if self.several == 0 { Awaited::No } else { Awaited::There }, Vec::new()),
        };
        Some((awaited, places))
    }

    fn sight(&self) -> Option<Sight> {
        let words = match &self.found {
            Some(thing) if thing.how.is_sure() => InSight::There((thing.x, thing.y)),
            Some(thing) if thing.how != How::Other => InSight::InAText,
            _ => InSight::No,
        };
        (!self.too_slow).then_some(Sight { words, pane: self.pane, empty: self.empty })
    }
}

/// Read the helper's answer to question `id`, and nothing else.
fn read_reply(line: &str, id: u64) -> Result<RawUiaFollowReply, String> {
    let reply: RawUiaFollowReply =
        serde_json::from_str(line.trim()).map_err(|e| tf!("UIA JSON parse error: {e}", "Knappläsaren gav ett svar som inte gick att läsa: {e}"))?;
    if reply.id != Some(id) {
        return Err(t("UIA helper answered another question.", "Knappläsaren svarade på en annan fråga.").to_string());
    }
    Ok(reply)
}

/// The windows that have been too slow to tell what is in them.
#[derive(Default)]
struct SlowApps(HashMap<u64, Slow>);

#[derive(Clone, Copy)]
struct Slow {
    at: Instant,
    /// How many times in a row.
    times: u32,
    /// It was only a look at all of it, which gets less time. What is at a place may be quick to
    /// tell all the same.
    only_looks: bool,
    /// When it didn't even tell what is at a place. Then it hangs.
    hung: Option<Instant>,
}

/// What to ask an app about.
#[derive(Debug, PartialEq)]
enum Way {
    Ask,
    /// What is in it can only be read.
    OnlyRead,
    /// It hangs, and nobody waits for it again right after.
    Leave,
}

impl SlowApps {
    fn how_to_ask(&self, window: u64, a_look: bool, now: Instant) -> Way {
        let is_within = |at: Instant, seconds: u64| now.saturating_duration_since(at) < Duration::from_secs(seconds);
        match self.0.get(&window) {
            Some(slow) if slow.hung.is_some_and(|at| is_within(at, 10)) => Way::Leave,
            // It may only have had much to do for a moment. But one that is slow again most likely stays
            // so, such as an older program with thousands of rows.
            Some(slow) if (a_look || !slow.only_looks) && is_within(slow.at, if slow.times > 1 { 120 } else { 10 }) => Way::OnlyRead,
            _ => Way::Ask,
        }
    }

    fn took_too_long(&mut self, window: u64, a_look: bool, now: Instant) {
        const STALE: Duration = Duration::from_secs(600);
        const MAX_ENTRIES: usize = 256;
        self.0
            .retain(|_, slow| now.saturating_duration_since(slow.at) < STALE);
        if !self.0.contains_key(&window) && self.0.len() >= MAX_ENTRIES {
            if let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, slow)| slow.at)
                .map(|(&k, _)| k)
            {
                self.0.remove(&oldest);
            }
        }
        let before = self.0.get(&window);
        let slow = Slow { at: now, times: 1 + before.map_or(0, |before| before.times), only_looks: a_look && before.is_none_or(|before| before.only_looks), hung: None };
        self.0.insert(window, slow);
    }

    /// It answered in time. A question about a place says nothing about a look at all of it.
    fn told(&mut self, window: u64, a_look: bool) {
        if a_look || !self.0.get(&window).is_some_and(|slow| slow.only_looks) {
            self.0.remove(&window);
        }
    }

    fn hangs(&mut self, window: u64, now: Instant) {
        if let Some(slow) = self.0.get_mut(&window) {
            slow.hung = Some(now);
        }
    }
}

/// Which window a question is about: the one at its place, or else the one in front.
fn window_asked_about(wanted: &serde_json::Value) -> u64 {
    let place = if wanted["anywhere"] == true { [&wanted["elsewhere"][0], &wanted["elsewhere"][1]] } else { [&wanted["x"], &wanted["y"]] };
    let there = match place.map(|n| n.as_i64()) {
        [Some(x), Some(y)] => glide_core::system::window_at(x as i32, y as i32),
        _ => 0,
    };
    if there == 0 { glide_core::system::active_window() } else { there }
}

pub struct UiaClient {
    /// Answers instead of the real one.
    #[cfg(test)]
    made_up: crate::desktop::Desktop,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
    next_id: u64,
    slow: SlowApps,
}

impl UiaClient {
    pub fn new(_pc: &crate::desktop::Desktop) -> Self {
        Self {
            #[cfg(test)]
            made_up: _pc.clone(),
            child: None,
            stdin: None,
            stdout: None,
            next_id: 1,
            slow: Default::default(),
        }
    }

    pub fn find_binary() -> Option<PathBuf> {
        find_bundled_file(&[
            "glide-uia.exe",
            #[cfg(debug_assertions)]
            "rust/target/release/glide-uia.exe",
            #[cfg(debug_assertions)]
            "rust/target/debug/glide-uia.exe",
            #[cfg(debug_assertions)]
            "target/release/glide-uia.exe",
            #[cfg(debug_assertions)]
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
            .ok_or_else(|| t("glide-uia.exe helper not found.", "glide-uia.exe saknas i installationen.").to_string())?;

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
            .map_err(|e| tf!("Could not start glide-uia.exe: {e}", "Kunde inte starta glide-uia.exe: {e}"))?;
        assign_to_job(&child);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(BufReader::new);
        self.child = Some(child);
        self.stdin = stdin;
        self.stdout = stdout;
        Ok(())
    }

    /// Ask the helper one question. After any failure the helper is stopped, so
    /// a late answer can never be taken for the answer to the next question.
    async fn send_follow(&mut self, mut payload: serde_json::Value) -> Result<RawUiaFollowReply, String> {
        let id = self.next_id;
        self.next_id += 1;
        payload["id"] = id.into();
        self.ensure_started().await?;
        let reply = self.ask(&payload, id).await;
        if reply.is_err() {
            self.stop().await;
        }
        reply
    }

    async fn ask(&mut self, payload: &serde_json::Value, id: u64) -> Result<RawUiaFollowReply, String> {
        let (Some(stdin), Some(reader)) = (&mut self.stdin, &mut self.stdout) else {
            return Err(t("UIA helper isn’t running.", "Knappläsaren är inte igång.").to_string());
        };
        let line = format!("{payload}\n");
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| tf!("UIA write failed: {e}", "Knappläsaren tog inte emot frågan: {e}"))?;
        stdin.flush().await.map_err(|e| tf!("UIA flush failed: {e}", "Knappläsaren tog inte emot frågan: {e}"))?;
        let mut out = String::new();
        // The helper itself may use 3 seconds to list the controls of a large page.
        let n = tokio::time::timeout(std::time::Duration::from_secs(4), reader.read_line(&mut out))
            .await
            .map_err(|_| t("UIA helper timed out.", "Knappläsaren svarade inte i tid.").to_string())?
            .map_err(|e| tf!("UIA read failed: {e}", "Knappläsaren svarade inte: {e}"))?;
        if n == 0 {
            return Err(t("UIA helper closed stream.", "Knappläsaren avslutades.").to_string());
        }
        read_reply(&out, id)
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
        #[cfg(test)]
        if true {
            return Ok(self.made_up.focus());
        }
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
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
            writes: f.writes,
            one_line: f.one_line,
            menu: f.menu,
        }))
    }

    /// List accessible interactive controls on the active window (normalized to `mon`).
    pub async fn list_controls(
        &mut self,
        mon: glide_core::system::MonitorRect,
        at: Option<(i32, i32)>,
    ) -> Result<(String, Vec<UiaControlItem>), String> {
        #[cfg(test)]
        if true {
            return Ok((String::new(), self.made_up.buttons()));
        }
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
                "self": std::process::id(),
                "named": true,
                "at": at.map(|(x, y)| serde_json::json!({"x": x, "y": y})),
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

    /// The names on the window in front, to help Whisper with them. `None` when the app takes too long.
    /// `at` is somewhere on it, when Glide's own bar is in front of it.
    pub async fn names(&mut self, mon: glide_core::system::MonitorRect, at: Option<(i32, i32)>) -> Option<Vec<String>> {
        const MOST: Duration = Duration::from_millis(700);
        let Ok(listed) = tokio::time::timeout(MOST, self.list_controls(mon, at)).await else {
            // A late answer mustn't be taken for the next one.
            self.stop().await;
            return None;
        };
        Some(listed.ok()?.1.into_iter().map(|it| it.name).filter(|name| !name.is_empty()).collect())
    }

    /// The only thing in the app with this window that can be meant by these words, while someone still talks (`alone` in
    /// `find.rs`). `None` when there is no such thing, or the app is too slow to tell.
    pub async fn only_one(&mut self, words: &str, window: u64, scale: f64) -> Option<FoundControl> {
        const MOST: Duration = Duration::from_millis(900);
        #[cfg(test)]
        if true {
            return self.made_up.find(words, "", None, false).found;
        }
        let wanted = serde_json::json!({"find": words, "anywhere": true, "alone": true, "window": window, "scale": scale});
        let slow = self.slow.how_to_ask(window, true, Instant::now()) != Way::Ask;
        if slow { None } else { self.ask_to_look(&wanted, MOST).await?.found }
    }

    /// Probe the exact UIA control under desktop pixel coordinates `(px_x, px_y)` on `window_id`.
    pub async fn probe_at(
        &mut self,
        window_id: &str,
        px_x: i32,
        px_y: i32,
        mon: glide_core::system::MonitorRect,
    ) -> Result<Option<UiaControlItem>, String> {
        #[cfg(test)]
        if true {
            return Ok(self.made_up.probe(px_x, px_y));
        }
        if window_id.is_empty() {
            return Ok(None);
        }
        let reply = self
            .send_follow(serde_json::json!({
                "follow": true,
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

    /// Find the thing with `words` on it, at most `reach` pixels from `at`. Of several, it's
    /// the one with `beside` beside it. Without a place, it's found only if there is one of it
    /// in the app in front.
    pub async fn find(&mut self, (words, beside): (&str, &str), at: Option<(i32, i32)>, reach: f64, scale: f64, pointed: Pointed) -> Answer {
        #[cfg(test)]
        if true {
            return self.made_up.find(words, beside, at, pointed == Pointed::Closely);
        }
        let (x, y) = at.unwrap_or_default();
        self.look_for(serde_json::json!({
            "find": words, "beside": beside, "x": x, "y": y, "reach": reach, "scale": scale, "anywhere": at.is_none(),
            "exact": pointed == Pointed::Closely, "drag": pointed == Pointed::ToDrag,
        })).await
    }

    /// Whether the words are anywhere in the app in front, or in the window at `elsewhere`, and where. They
    /// may be in several places. `None` when it's too slow to tell.
    pub async fn is_there(&mut self, words: &str, elsewhere: Option<(i32, i32)>, scale: f64) -> Option<(Awaited, Vec<(i32, i32)>)> {
        #[cfg(test)]
        if true {
            return self.made_up.find(words, "", elsewhere, false).awaited(words);
        }
        self.look_for(serde_json::json!({"find": words, "scale": scale, "anywhere": true, "elsewhere": elsewhere})).await.awaited(words)
    }

    /// Whether they can be seen in the window at a place, or only in the list there. `None` when
    /// it's too slow to tell.
    pub async fn can_be_seen(&mut self, words: &str, (x, y): (i32, i32), scale: f64, in_the_list: bool) -> Option<Sight> {
        #[cfg(test)]
        if true {
            return self.made_up.can_be_seen(words, (x, y), in_the_list).sight();
        }
        self.look_for(serde_json::json!({"find": words, "x": x, "y": y, "scale": scale, "seen": true, "list": in_the_list})).await.sight()
    }

    /// Get the app at a place to scroll to something with these words, which it has further down
    /// or up in the list there, or else in the window. They may also say what a picture looks like,
    /// unless they are `surely` on it. What is found can be seen now.
    pub async fn scroll_to(&mut self, words: &str, (x, y): (i32, i32), scale: f64, surely: bool, only_in_the_list: bool) -> Answer {
        #[cfg(test)]
        if true {
            return self.made_up.scroll_to(words, (x, y), surely, only_in_the_list);
        }
        self.look_for(serde_json::json!({"find": words, "x": x, "y": y, "scale": scale, "scroll": true, "exact": surely, "list": only_in_the_list})).await
    }

    async fn look_for(&mut self, mut wanted: serde_json::Value) -> Answer {
        /// A click shouldn't wait long for an app that answers slowly, and a search looks many times.
        const FOR_A_CLICK: Duration = Duration::from_millis(2500);
        const FOR_A_LOOK: Duration = Duration::from_millis(1200);
        let too_slow = Answer { too_slow: true, ..Default::default() };
        let (window, a_look) = (window_asked_about(&wanted), wanted["seen"] == true);
        match self.slow.how_to_ask(window, a_look, Instant::now()) {
            Way::Leave => return too_slow,
            Way::OnlyRead => {}
            Way::Ask => {
                // The helper takes a while to start.
                let patience = if a_look && self.child.is_some() { FOR_A_LOOK } else { FOR_A_CLICK };
                if let Some(answer) = self.ask_to_look(&wanted, patience).await {
                    self.slow.told(window, a_look);
                    return answer;
                }
                self.slow.took_too_long(window, a_look, Instant::now());
            }
        }
        // The words can be read all the same, and that takes no time from the app. But it can't be
        // asked to scroll. And what nobody can read there may still have that name.
        if wanted["scroll"] == true {
            return too_slow;
        }
        wanted["only_read"] = true.into();
        let patience = if self.child.is_some() { FOR_A_LOOK } else { FOR_A_CLICK };
        let Some(read) = self.ask_to_look(&wanted, patience).await else {
            self.slow.hangs(window, Instant::now());
            return too_slow;
        };
        let tells = !read.blind && (a_look || read.found.is_some() || read.several > 0 || read.near.is_some());
        if tells { read } else { too_slow }
    }

    /// `None` when there is no answer in time.
    async fn ask_to_look(&mut self, wanted: &serde_json::Value, patience: Duration) -> Option<Answer> {
        let question = self.send_follow(serde_json::json!({"follow": true, "self": std::process::id(), "wanted": wanted}));
        match tokio::time::timeout(patience, question).await {
            Ok(reply) => reply.ok().map(|reply| reply.answer.unwrap_or_default()),
            Err(_) => {
                self.stop().await;
                None
            }
        }
    }

    /// Get the window in front to tell what is in it. Browsers only begin to do
    /// that when someone asks, so it's done before anything is clicked.
    pub async fn wake(&mut self) {
        if cfg!(test) {
            return;
        }
        let question = self.send_follow(serde_json::json!({"follow": true, "self": std::process::id(), "wake": true}));
        if tokio::time::timeout(std::time::Duration::from_millis(1500), question).await.is_err() {
            self.stop().await;
        }
    }

    pub async fn stop(&mut self) {
        self.stdin = None;
        self.stdout = None;
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_that_stays_slow_is_left_alone_for_longer() {
        let (now, mut slow) = (Instant::now(), SlowApps::default());
        let later = |seconds| now + Duration::from_secs(seconds);
        assert_eq!(slow.how_to_ask(7, false, now), Way::Ask);
        slow.took_too_long(7, false, now);
        assert_eq!([(7, 9), (7, 11), (8, 1)].map(|(window, at)| slow.how_to_ask(window, false, later(at))), [Way::OnlyRead, Way::Ask, Way::Ask]);
        slow.took_too_long(7, false, later(11));
        assert_eq!([100, 140].map(|at| slow.how_to_ask(7, false, later(at))), [Way::OnlyRead, Way::Ask]);
        // Not even what is at a place.
        slow.hangs(7, later(20));
        assert_eq!([21, 31].map(|at| slow.how_to_ask(7, false, later(at))), [Way::Leave, Way::OnlyRead]);
        slow.told(7, false);
        assert_eq!(slow.how_to_ask(7, false, later(32)), Way::Ask);
    }

    /// The AI goes back and forth between an old program and a browser.
    #[test]
    fn a_quick_app_makes_nobody_forget_a_slow_one() {
        let (now, mut slow) = (Instant::now(), SlowApps::default());
        slow.took_too_long(7, false, now);
        slow.told(8, false);
        slow.took_too_long(9, false, now);
        assert_eq!([7, 8, 9].map(|window| slow.how_to_ask(window, false, now)), [Way::OnlyRead, Way::Ask, Way::OnlyRead]);
    }

    /// A look at all of a large page gets less time than a question about a place on it.
    #[test]
    fn a_page_that_is_slow_to_look_through_can_still_be_scrolled() {
        let (now, mut slow) = (Instant::now(), SlowApps::default());
        slow.took_too_long(7, true, now);
        slow.told(7, false);
        assert_eq!([true, false].map(|a_look| slow.how_to_ask(7, a_look, now)), [Way::OnlyRead, Way::Ask]);
        slow.took_too_long(7, false, now);
        slow.took_too_long(7, true, now);
        assert_eq!([true, false].map(|a_look| slow.how_to_ask(7, a_look, now)), [Way::OnlyRead, Way::OnlyRead]);
    }

    #[test]
    fn whisper_leaves_half_of_the_processor_alone() {
        assert_eq!([1, 4, 8, 16, 24, 64].map(whisper_threads), [4, 4, 4, 8, 12, 12]);
    }

    /// Above and below are counted in how much of a list that shows, and that may get more.
    #[test]
    fn a_list_is_the_same_with_more_room_and_stands_where_it_did() {
        let list = Pane { id: 7, left: 0, top: 100, width: 300, height: 200, above: 1.2, below: 0.005 };
        let more = Pane { top: 60, height: 240, above: 1.0, ..list };
        assert!(list.is_the_same(&more) && list.has_gone(&more) < 0.001);
        assert!((list.has_gone(&Pane { above: 1.5, ..more }) - 0.5).abs() < 0.001);
        assert!(!list.is_the_same(&Pane { id: 8, ..list }) && list.goes_on(-1) && !list.goes_on(1));
        // Nobody knows which one it is. Then it's the one in the same place.
        assert!(list.is_the_same(&Pane { id: 0, ..list }) && !list.is_the_same(&Pane { id: 0, ..more }));
    }

    #[test]
    fn slow_apps_prunes_stale_entries_and_caps_size() {
        let (now, mut slow) = (Instant::now(), SlowApps::default());
        slow.took_too_long(1, false, now);
        let later = now + Duration::from_secs(601);
        slow.took_too_long(2, false, later);
        assert!(!slow.0.contains_key(&1));
        for w in 10..310u64 {
            slow.took_too_long(w, false, later);
        }
        assert!(slow.0.len() <= 256);
        assert!(slow.0.contains_key(&309));
    }

    #[test]
    fn an_answer_to_another_question_is_refused() {
        let line = r#"{"id":7,"focus":null,"view":{"window":"w","controls":[{"id":"a","name":"Home"}]}}"#;
        assert!(read_reply(line, 7).unwrap().view.is_some());
        assert!(read_reply(line, 8).is_err());
        assert!(read_reply(r#"{"id":null,"focus":null}"#, 8).is_err());
        assert!(read_reply("", 1).is_err());
    }
}
