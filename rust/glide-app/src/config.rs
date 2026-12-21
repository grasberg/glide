//! Atomic configuration storage (`%APPDATA%\Glide\preferences.json`),
//! Windows DPAPI encrypted API key management, and saved workflows.

use glide_core::lang::t;
use glide_core::tf;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Provider {
    /// One key for models from many companies, so it's where new people start.
    #[default]
    OpenRouter,
    Gemini,
    OpenAi,
    Claude,
}

/// Services earlier versions could use as the main AI: what settings call them, and their names.
const OLD_PROVIDERS: [(&str, &str); 6] = [
    ("deepseek", "DeepSeek"),
    ("trustedrouter", "TrustedRouter"),
    ("vercel", "Vercel AI Gateway"),
    ("custom", "your own server"),
    ("ollama", "Ollama"),
    ("here", "AI on this PC"),
];

impl Provider {
    pub const ALL: [Provider; 4] = [
        Provider::OpenRouter,
        Provider::Gemini,
        Provider::OpenAi,
        Provider::Claude,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
            Self::Claude => "claude",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenRouter => "OpenRouter",
            Self::Gemini => "Google Gemini",
            Self::OpenAi => "OpenAI",
            Self::Claude => "Claude",
        }
    }

    pub fn default_model(self) -> &'static str {
        crate::models::choices(self)[0].id
    }

    pub fn base_url(self) -> &'static str {
        match self {
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Claude => "https://api.anthropic.com/v1",
        }
    }

    pub fn env_key_name(self) -> &'static str {
        match self {
            Self::OpenRouter => "OPENROUTER_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Claude => "ANTHROPIC_API_KEY",
        }
    }

    /// Official HTTPS dashboard URL and short display name where users can create an API key.
    pub fn api_key_url(self) -> (&'static str, &'static str) {
        match self {
            Self::OpenRouter => ("https://openrouter.ai/keys", "OpenRouter"),
            Self::Gemini => ("https://aistudio.google.com/api-keys", "Google AI Studio"),
            Self::OpenAi => ("https://platform.openai.com/api-keys", "OpenAI Platform"),
            Self::Claude => ("https://platform.claude.com/settings/keys", "Claude Console"),
        }
    }
}

/// Whose key this looks like, when that clearly isn't `provider`. A key may only
/// be sent to the company it belongs to (AI-3). Unknown shapes pass.
fn foreign_key_owner(provider: Provider, key: &str) -> Option<&'static str> {
    let (owner, name) = if key.starts_with("AIza") || key.starts_with("AQ.") {
        (Some(Provider::Gemini), "Google Gemini")
    } else if key.starts_with("sk-or-") {
        (Some(Provider::OpenRouter), "OpenRouter")
    } else if key.starts_with("sk-ant-") {
        (Some(Provider::Claude), "Claude")
    } else if key.starts_with("vck_") {
        (None, "Vercel")
    } else if key.starts_with("sk-") && provider != Provider::OpenAi {
        // Several services use this prefix, but the others here have their own.
        (None, t("another service, such as OpenAI or DeepSeek", "en annan tjänst, till exempel OpenAI eller DeepSeek"))
    } else {
        return None;
    };
    (owner != Some(provider)).then_some(name)
}

/// Take out an AI that Glide no longer offers, and keep every other setting.
/// Returns its name, so nobody is moved to another company without knowing (AI-5).
fn drop_old_provider(saved: &mut serde_json::Value) -> Option<String> {
    let saved = saved.as_object_mut()?;
    if let Some(keys) = saved.get_mut("encrypted_keys").and_then(|k| k.as_object_mut()) {
        keys.retain(|id, _| !OLD_PROVIDERS.iter().any(|(old, _)| old == id));
    }
    let id = saved.get("provider")?.as_str().unwrap_or_default().to_string();
    if Provider::ALL.iter().any(|p| p.id() == id) {
        return None;
    }
    for name in ["provider", "model", "setup_done"] {
        saved.remove(name);
    }
    let known = OLD_PROVIDERS.iter().find(|(old, _)| *old == id);
    Some(known.map_or("the AI you used", |(_, name)| name).to_string())
}

/// Every saved setting that can be read. One that can't gets its default and
/// doesn't take the others with it.
fn readable_settings(saved: serde_json::Value) -> AppConfig {
    let serde_json::Value::Object(mut saved) = saved else {
        return AppConfig::default();
    };
    if let Some(keys) = saved.get_mut("encrypted_keys").and_then(|k| k.as_object_mut()) {
        keys.retain(|_, key| key.is_string());
    }
    saved.retain(|name, value| {
        let alone = serde_json::json!({ name: value });
        serde_json::from_value::<AppConfig>(alone).is_ok()
    });
    serde_json::from_value(saved.into()).unwrap_or_default()
}

/// Keep the settings file as it is, and say so. Keys in it stay encrypted.
fn keep_unread_copy(path: &std::path::Path) -> String {
    let copy = path.with_extension("unread.json");
    match fs::copy(path, &copy) {
        Ok(_) => tf!(
            "Some of your settings couldn’t be read, so check Settings. The old file is saved as {}.", "En del av dina inställningar gick inte att läsa, så kontrollera Inställningar. Den gamla filen är sparad som {}.",
            copy.file_name().unwrap_or_default().to_string_lossy()
        ),
        Err(_) => t("Your settings couldn’t be read, so check Settings.", "Dina inställningar gick inte att läsa, så kontrollera Inställningar.").to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum ReviewMode {
    #[default]
    Matters,
    All,
    Never,
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Language {
    #[default]
    Auto,
    En,
    Sv,
}


impl Language {
    pub fn code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::Sv => "sv",
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Svenska & English)",
            Self::Sv => "Svenska",
            Self::En => "English",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CursorSpeed {
    Slow,
    #[default]
    Normal,
    Fast,
    Instant,
}

impl CursorSpeed {
    pub fn move_duration_ms(self) -> u64 {
        match self {
            Self::Slow => 480,
            Self::Normal => 220,
            Self::Fast => 95,
            Self::Instant => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OverlayStyle {
    /// Default sea-ink & signal yellow (`design/tokens.json`)
    #[default]
    Fairway,
    Ocean,
    HighContrast,
    Amber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpeechMode {
    /// 100% offline speech-to-text via bundled/downloaded local `whisper-server.exe`.
    #[default]
    LocalWhisper,
    /// Send only each completed voice clip to Google Gemini to transcribe to text,
    /// then run local fast-path commands and your selected main AI provider.
    GeminiStt,
    /// Full-duplex Gemini Live WebSocket streaming voice + adaptive screen video + tools,
    /// with live input/output audio transcription.
    GeminiLive,
}

pub const GEMINI_LIVE_MODELS: [&str; 3] = [
    "gemini-live-1",
    "gemini-4-live",
    "gemini-live-duplex-1",
];

/// What Settings says about a live model. Empty for one someone typed in.
pub fn gemini_live_model_note(model: &str) -> &'static str {
    match model {
        "gemini-live-1" => t("Recommended. Speaks Swedish, English and over 70 other languages.", "Rekommenderas. Pratar svenska, engelska och över 70 andra språk."),
        "gemini-4-live" => t("The version before, for comparison. Also speaks over 70 languages.", "Föregångaren, om du vill jämföra. Pratar också över 70 språk."),
        "gemini-live-duplex-1" => {
            t("For talking, not for control: in our test it said it was working but never sent an action. Listens while it talks. Best in English. Google bills every minute the microphone is on, even in silence. It can’t take typed text, so that goes to your main AI. One picture of the screen a second at most.", "För samtal, inte för att styra: i vårt test sa den att den arbetade men gjorde aldrig något. Lyssnar medan den pratar. Bäst på engelska. Google tar betalt för varje minut mikrofonen är på, även när det är tyst. Den kan inte ta emot skriven text, så den går till din huvud-AI. Högst en skärmbild i sekunden.")
        }
        _ => "",
    }
}

/// Models earlier versions of Glide offered. Google has retired them or no
/// longer lists them, so a saved choice moves to the first model above.
const OLD_GEMINI_LIVE_MODELS: [&str; 3] = [
    "gemini-2.5-flash-native-audio-preview-09-2025",
    "gemini-2.5-flash-native-audio-latest",
    "gemini-2.0-flash-live-001",
];

pub const GEMINI_LIVE_VOICES: [&str; 6] = [
    "Aoede", "Puck", "Kore", "Charon", "Fenrir", "Zephyr",
];

pub const GEMINI_STT_MODELS: [&str; 2] = [
    "gemini-2.5-flash",
    "gemini-2.5-flash-lite",
];

pub type Rgb = (u8, u8, u8);

impl OverlayStyle {
    /// Returns `(accent_rgb, bg_rgb, text_rgb)` for overlay cursor, border, and labels.
    pub fn colors(self) -> (Rgb, Rgb, Rgb) {
        match self {
            Self::Fairway => ((245, 197, 24), (16, 49, 61), (243, 245, 242)),
            Self::Ocean => ((95, 211, 194), (11, 36, 52), (240, 249, 250)),
            Self::HighContrast => ((255, 230, 0), (8, 8, 10), (255, 255, 255)),
            Self::Amber => ((255, 175, 69), (28, 22, 16), (252, 248, 240)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub setup_done: bool,
    pub provider: Provider,
    pub model: String,
    /// An AI this person used that Glide no longer offers. Set until they choose another.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_ai: Option<String>,
    /// What to tell someone whose saved settings couldn't all be read.
    #[serde(skip)]
    pub load_note: Option<String>,
    pub review: ReviewMode,
    /// Opt-in setting (off by default, human-toggleable only in Settings):
    /// disables all approval prompts, focus/pixel/takeover pauses, and app/shell blocks on this PC.
    /// Stop / Esc cancellation, DPAPI key encryption, and process isolation always stay active.
    #[serde(default)]
    pub allow_all: bool,
    /// Opt-in setting (off by default): share up to 48 sanitized UIA button/link
    /// names and temporary single-use references with the active AI so it can call `click_control`.
    /// Also active automatically when `allow_all` is enabled.
    #[serde(default)]
    pub share_controls: bool,
    /// Speculative early execution for unambiguous safe local commands while still speaking,
    /// plus pre-capturing context before end-of-speech.
    #[serde(default = "default_true")]
    pub act_while_speaking: bool,
    /// Adaptive frame rate for Gemini Live video streaming (1, 2, or 4 fps with frame-diff skip).
    #[serde(default = "default_live_fps")]
    pub live_video_fps: u8,
    /// Selected local Whisper speech-to-text model id (defaults to bundled `"base-q5_1"`).
    #[serde(default = "default_whisper_model")]
    pub whisper_model: String,
    /// Explicit voice/speech mode: Local Whisper (offline), Gemini STT (cloud speech-to-text),
    /// or Gemini Live (full-duplex voice + live screen video).
    #[serde(default)]
    pub speech_mode: SpeechMode,
    /// Google Gemini model used when `speech_mode == SpeechMode::GeminiStt`.
    #[serde(default = "default_gemini_stt_model")]
    pub gemini_stt_model: String,
    /// Google Gemini Live model used when `speech_mode == SpeechMode::GeminiLive`.
    #[serde(default = "default_gemini_live_model")]
    pub gemini_live_model: String,
    /// Prebuilt voice name used in Gemini Live audio replies.
    #[serde(default = "default_gemini_live_voice")]
    pub gemini_live_voice: String,
    /// When `false`, Gemini Live stays silent and only streams text transcripts.
    #[serde(default = "default_true")]
    pub gemini_live_reply_audio: bool,
    /// Animation speed for Glide's dedicated AI cursor & drag motion.
    #[serde(default)]
    pub cursor_speed: CursorSpeed,
    /// Visual theme for Glide's screen overlay marks & AI cursor.
    #[serde(default)]
    pub overlay_style: OverlayStyle,
    pub language: Language,
    pub hotkey: String,
    pub mic_device: String,
    pub open_at_login: bool,
    pub screen_index: usize,
    pub instructions: String,
    pub voice_live: bool,
    /// Map of provider id -> DPAPI-encrypted Base64 API key. Never stored in plaintext.
    pub encrypted_keys: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

fn default_live_fps() -> u8 {
    4
}

fn default_whisper_model() -> String {
    "base-q5_1".to_string()
}

fn default_gemini_stt_model() -> String {
    GEMINI_STT_MODELS[0].to_string()
}

fn default_gemini_live_model() -> String {
    GEMINI_LIVE_MODELS[0].to_string()
}

fn default_gemini_live_voice() -> String {
    GEMINI_LIVE_VOICES[0].to_string()
}

/// Verified multilingual `whisper.cpp` GGML models (sizes & SHA-256 straight from Hugging Face).
#[derive(Debug, Clone, Copy)]
pub struct WhisperModelSpec {
    pub id: &'static str,
    pub filename: &'static str,
    pub label: &'static str,
    pub size_label: &'static str,
    /// In English and Swedish.
    pub detail: (&'static str, &'static str),
    pub expected_bytes: u64,
    pub sha256: &'static str,
    pub bundled: bool,
    pub download_url: &'static str,
}

pub const WHISPER_MODELS: [WhisperModelSpec; 6] = [
    WhisperModelSpec {
        id: "base-q5_1",
        filename: "ggml-base-q5_1.bin",
        label: "Base (q5_1)",
        size_label: "57 MB",
        detail: ("Built-in · Fastest on CPU", "Följer med · Snabbast"),
        expected_bytes: 59_707_625,
        sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
        bundled: true,
        download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin",
    },
    WhisperModelSpec {
        id: "small-q5_1",
        filename: "ggml-small-q5_1.bin",
        label: "Small (q5_1)",
        size_label: "181 MB",
        detail: ("Suggested · Much better Swedish, still fast", "Förslag · Mycket bättre svenska, ändå snabb"),
        expected_bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        bundled: false,
        download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin",
    },
    WhisperModelSpec {
        id: "small-q8_0",
        filename: "ggml-small-q8_0.bin",
        label: "Small (q8_0)",
        size_label: "252 MB",
        detail: ("Higher precision Small", "Small med högre precision"),
        expected_bytes: 264_464_607,
        sha256: "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f",
        bundled: false,
        download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q8_0.bin",
    },
    WhisperModelSpec {
        id: "medium-q5_0",
        filename: "ggml-medium-q5_0.bin",
        label: "Medium (q5_0)",
        size_label: "514 MB",
        detail: ("Very accurate · Slower on CPU", "Mycket träffsäker · Långsammare"),
        expected_bytes: 539_212_467,
        sha256: "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f",
        bundled: false,
        download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-medium-q5_0.bin",
    },
    WhisperModelSpec {
        id: "large-v3-turbo-q5_0",
        filename: "ggml-large-v3-turbo-q5_0.bin",
        label: "Large-v3-Turbo (q5_0)",
        size_label: "547 MB",
        detail: ("Best accuracy for size & speed", "Bäst för sin storlek och fart"),
        expected_bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        bundled: false,
        download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q5_0.bin",
    },
    WhisperModelSpec {
        id: "large-v3-turbo-q8_0",
        filename: "ggml-large-v3-turbo-q8_0.bin",
        label: "Large-v3-Turbo (q8_0)",
        size_label: "834 MB",
        detail: ("Near-full precision · Largest download", "Nästan full precision · Störst"),
        expected_bytes: 874_188_075,
        sha256: "317eb69c11673c9de1e1f0d459b253999804ec71ac4c23c17ecf5fbe24e259a1",
        bundled: false,
        download_url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-large-v3-turbo-q8_0.bin",
    },
];

pub fn find_whisper_spec(id: &str) -> Option<&'static WhisperModelSpec> {
    WHISPER_MODELS.iter().find(|m| m.id == id)
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            setup_done: false,
            provider: Provider::default(),
            model: Provider::default().default_model().to_string(),
            old_ai: None,
            load_note: None,
            review: ReviewMode::Matters,
            allow_all: false,
            share_controls: false,
            act_while_speaking: true,
            live_video_fps: 4,
            whisper_model: default_whisper_model(),
            speech_mode: SpeechMode::LocalWhisper,
            gemini_stt_model: default_gemini_stt_model(),
            gemini_live_model: default_gemini_live_model(),
            gemini_live_voice: default_gemini_live_voice(),
            gemini_live_reply_audio: true,
            cursor_speed: CursorSpeed::Normal,
            overlay_style: OverlayStyle::Fairway,
            language: Language::Auto,
            hotkey: "Ctrl+Space".to_string(),
            mic_device: String::new(),
            open_at_login: false,
            screen_index: 0,
            instructions: String::new(),
            voice_live: false,
            encrypted_keys: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    /// The language of everything Glide shows. Auto follows Windows.
    pub fn shows_swedish(&self) -> bool {
        match self.language {
            Language::Sv => true,
            Language::En => false,
            Language::Auto => glide_core::system::windows_in_swedish(),
        }
    }

    pub fn data_dir() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let p = PathBuf::from(appdata).join("Glide");
            let _ = fs::create_dir_all(&p);
            return p;
        }
        let p = PathBuf::from(".glide-data");
        let _ = fs::create_dir_all(&p);
        p
    }

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("preferences.json")
    }

    pub fn workflows_path() -> PathBuf {
        Self::data_dir().join("workflows.json")
    }

    pub fn whisper_models_dir() -> PathBuf {
        let p = Self::data_dir().join("models").join("whisper");
        let _ = fs::create_dir_all(&p);
        p
    }

    pub fn downloaded_whisper_path(spec: &WhisperModelSpec) -> PathBuf {
        Self::whisper_models_dir().join(spec.filename)
    }

    pub fn is_whisper_model_downloaded(id: &str) -> bool {
        let Some(spec) = find_whisper_spec(id) else {
            return false;
        };
        if spec.bundled {
            return true;
        }
        let p = Self::downloaded_whisper_path(spec);
        fs::metadata(&p)
            .map(|m| m.is_file() && m.len() == spec.expected_bytes)
            .unwrap_or(false)
    }

    pub fn delete_whisper_model(id: &str) -> Result<(), String> {
        let spec = find_whisper_spec(id).ok_or_else(|| t("Unknown Whisper model.", "Okänd Whisper-modell.").to_string())?;
        if spec.bundled {
            return Err(t("Built-in Base model cannot be deleted.", "Den inbyggda modellen Base kan inte tas bort.").to_string());
        }
        let p = Self::downloaded_whisper_path(spec);
        if p.exists() {
            fs::remove_file(&p).map_err(|e| tf!("Could not delete model: {e}", "Modellen kunde inte tas bort: {e}"))?;
        }
        let part = p.with_extension("bin.part");
        if part.exists() {
            let _ = fs::remove_file(&part);
        }
        Ok(())
    }

    pub fn load() -> Self {
        Self::load_from(&Self::config_path())
    }

    pub fn load_from(path: &PathBuf) -> Self {
        let raw = match fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => {
                let mut cfg = Self::default();
                if e.kind() != std::io::ErrorKind::NotFound {
                    cfg.load_note = Some(keep_unread_copy(path));
                }
                cfg.apply_env_defaults();
                return cfg;
            }
        };
        let mut saved: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        let old_ai = drop_old_provider(&mut saved);
        let mut unread = !saved.is_object();
        let mut cfg: Self = serde_json::from_value(saved.clone()).unwrap_or_else(|_| {
            unread = true;
            readable_settings(saved)
        });
        // Before anything is saved over it.
        if unread {
            cfg.load_note = Some(keep_unread_copy(path));
        }
        if old_ai.is_some() {
            cfg.old_ai = old_ai;
            // The same as when someone switches AI in Settings (AI-6).
            if cfg.review == ReviewMode::Never {
                cfg.review = ReviewMode::Matters;
            }
            cfg.share_controls = false;
        }
        // Settings that never named an AI meant the default of the time, Gemini.
        // A new default must not move anyone to another company (AI-5).
        if !raw.contains("\"provider\"") {
            cfg.provider = Provider::Gemini;
            if !raw.contains("\"model\"") {
                cfg.model.clear();
            }
        }
        if cfg.model.trim().is_empty() {
            cfg.model = cfg.provider.default_model().to_string();
        }
        if let Some(new) = crate::models::replacement(cfg.provider, &cfg.model) {
            cfg.model = new.to_string();
        }
        // Migrate legacy `voice_live: true` configs that predate explicit `speech_mode`.
        if !raw.contains("\"speech_mode\"") && cfg.voice_live {
            cfg.speech_mode = SpeechMode::GeminiLive;
        }
        cfg.voice_live = cfg.speech_mode == SpeechMode::GeminiLive;
        if cfg.gemini_stt_model.trim().is_empty() {
            cfg.gemini_stt_model = default_gemini_stt_model();
        }
        let live = cfg.gemini_live_model.trim();
        let live = live.strip_prefix("models/").unwrap_or(live);
        if live.is_empty() || OLD_GEMINI_LIVE_MODELS.contains(&live) {
            cfg.gemini_live_model = default_gemini_live_model();
        }
        if cfg.gemini_live_voice.trim().is_empty() {
            cfg.gemini_live_voice = default_gemini_live_voice();
        }
        cfg.apply_env_defaults();
        cfg
    }

    fn apply_env_defaults(&mut self) {
        #[cfg(windows)]
        {
            self.open_at_login = glide_core::system::get_open_at_login();
        }
    }

    /// Atomic save: write temp file in same directory, then replace.
    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::config_path())
    }

    pub fn save_to(&self, path: &PathBuf) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| tf!("Could not create config dir: {e}", "Mappen för inställningar kunde inte skapas: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| tf!("Could not serialize config: {e}", "Inställningarna kunde inte skrivas om: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json.as_bytes()).map_err(|e| tf!("Could not write config: {e}", "Inställningarna kunde inte skrivas: {e}"))?;
        // Windows rename fails if target exists in some older layers; remove first if rename fails.
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp, path).map_err(|e| tf!("Could not commit config: {e}", "Inställningarna kunde inte sparas: {e}"))?;
        }
        Ok(())
    }

    /// Human-readable status showing where a provider's API key comes from (never returns the secret).
    /// Whose key is saved for `provider`, when it clearly belongs elsewhere.
    fn saved_foreign_owner(&self, provider: Provider) -> Option<&'static str> {
        #[cfg(windows)]
        {
            let plain = glide_core::system::dpapi_decrypt(self.encrypted_keys.get(provider.id())?);
            foreign_key_owner(provider, plain.ok()?.trim())
        }
        #[cfg(not(windows))]
        {
            let _ = provider;
            None
        }
    }

    /// What to tell someone when `api_key` has nothing to use.
    pub fn missing_key_message(&self, provider: Provider, place: &str) -> String {
        match self.saved_foreign_owner(provider) {
            Some(owner) => tf!(
                "The key saved for {} is from {owner}. Paste a {} key in {place}.", "Nyckeln som är sparad för {} är från {owner}. Klistra in en nyckel för {} i {place}.",
                provider.label(),
                provider.label()
            ),
            None => tf!("Add your {} API key in {place} first.", "Lägg till din API-nyckel för {} i {place} först.", provider.label()),
        }
    }

    pub fn api_key_status(&self, provider: Provider) -> String {
        if self.api_key(provider).is_none() && self.saved_foreign_owner(provider).is_some() {
            return t("Wrong key", "Fel nyckel").to_string();
        }
        if let Some(cipher) = self.encrypted_keys.get(provider.id()) {
            #[cfg(windows)]
            if glide_core::system::dpapi_decrypt(cipher)
                .is_ok_and(|p| !p.trim().is_empty())
            {
                return t("Saved (encrypted)", "Sparad (krypterad)").to_string();
            }
            #[cfg(not(windows))]
            if !cipher.trim().is_empty() {
                return "Saved".to_string();
            }
        }
        let env_name = provider.env_key_name();
        if std::env::var(env_name).is_ok_and(|v| !v.trim().is_empty()) {
            return tf!("From env {env_name}", "Från miljövariabeln {env_name}");
        }
        tf!("Missing ({env_name})", "Saknas ({env_name})")
    }

    /// Resolve API key for a provider: encrypted DPAPI store first, then environment variable.
    /// A key that clearly belongs to another company is never returned, so it can't be sent.
    pub fn api_key(&self, provider: Provider) -> Option<String> {
        if let Some(cipher) = self.encrypted_keys.get(provider.id()) {
            #[cfg(windows)]
            if let Ok(plain) = glide_core::system::dpapi_decrypt(cipher) {
                let t = plain.trim();
                if !t.is_empty() && foreign_key_owner(provider, t).is_none() {
                    return Some(t.to_string());
                }
            }
        }
        let key = std::env::var(provider.env_key_name()).ok()?;
        let t = key.trim();
        (!t.is_empty() && foreign_key_owner(provider, t).is_none()).then(|| t.to_string())
    }

    pub fn set_api_key(&mut self, provider: Provider, plaintext: &str) -> Result<(), String> {
        let trimmed = plaintext.trim();
        if trimmed.is_empty() {
            self.encrypted_keys.remove(provider.id());
            return Ok(());
        }
        if let Some(owner) = foreign_key_owner(provider, trimmed) {
            return Err(tf!(
                "Not saved. This key is from {owner}, not {}.", "Inte sparad. Nyckeln är från {owner}, inte {}.",
                provider.label()
            ));
        }
        #[cfg(windows)]
        {
            let cipher = glide_core::system::dpapi_encrypt(trimmed)
                .map_err(|e| tf!("DPAPI encrypt failed: {e}", "Nyckeln kunde inte krypteras: {e}"))?;
            self.encrypted_keys.insert(provider.id().to_string(), cipher);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err("DPAPI key storage is only available on Windows".to_string())
        }
    }

    pub fn has_key_for(&self, provider: Provider) -> bool {
        self.api_key(provider).is_some()
    }

    /// Whether Glide opens with setup, because there is no AI to ask.
    pub fn needs_setup(&self) -> bool {
        !self.setup_done && (self.old_ai.is_some() || !self.has_key_for(self.provider))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkflowStore {
    pub items: BTreeMap<String, Vec<glide_core::validate::Step>>,
}

impl WorkflowStore {
    pub fn load() -> Self {
        let Ok(raw) = fs::read_to_string(AppConfig::workflows_path()) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = AppConfig::workflows_path();
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json.as_bytes()).map_err(|e| e.to_string())?;
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&path);
            fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_config_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.set_api_key(Provider::OpenAi, "sk-test-12345").unwrap();
        // Ciphertext must never equal plaintext
        let stored = cfg.encrypted_keys.get("openai").unwrap();
        assert_ne!(stored, "sk-test-12345");
        assert!(!stored.contains("sk-test"));
        assert_eq!(cfg.api_key(Provider::OpenAi).as_deref(), Some("sk-test-12345"));

        let tmp = std::env::temp_dir().join("glide_test_prefs.json");
        cfg.save_to(&tmp).unwrap();
        let loaded = AppConfig::load_from(&tmp);
        assert_eq!(
            loaded.api_key(Provider::OpenAi).as_deref(),
            Some("sk-test-12345")
        );
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn one_unreadable_setting_never_takes_the_others_with_it() {
        let dir = std::env::temp_dir().join(format!("glide_unread_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (path, copy) = (dir.join("preferences.json"), dir.join("preferences.unread.json"));
        let mut cfg = AppConfig {
            setup_done: true,
            provider: Provider::Claude,
            instructions: "Kort svar".into(),
            screen_index: 1,
            ..Default::default()
        };
        cfg.set_api_key(Provider::Claude, "sk-ant-test-12345").unwrap();
        cfg.save_to(&path).unwrap();
        assert!(AppConfig::load_from(&path).load_note.is_none());
        assert!(!copy.exists());

        let mut saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        saved["speech_mode"] = "telepathy".into();
        saved["review"] = "sometimes".into();
        saved["allow_all"] = "yes".into();
        let newer = saved.to_string();
        fs::write(&path, &newer).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.provider, Provider::Claude);
        assert_eq!(loaded.instructions, "Kort svar");
        assert_eq!(loaded.screen_index, 1);
        assert_eq!(loaded.api_key(Provider::Claude).as_deref(), Some("sk-ant-test-12345"));
        assert_eq!(loaded.speech_mode, SpeechMode::LocalWhisper);
        assert_eq!(loaded.review, ReviewMode::Matters);
        assert!(!loaded.allow_all && !loaded.needs_setup());
        assert!(loaded.load_note.is_some_and(|n| n.contains("preferences.unread.json")));
        assert_eq!(fs::read_to_string(&copy).unwrap(), newer);

        // Half a file, as after a power cut.
        fs::write(&path, &newer[..newer.len() / 2]).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert!(loaded.load_note.is_some() && loaded.needs_setup());
        assert_eq!(fs::read_to_string(&copy).unwrap(), newer[..newer.len() / 2]);
        fs::remove_dir_all(&dir).unwrap();
        assert!(AppConfig::load_from(&path).load_note.is_none(), "a first start isn't a problem");
    }

    #[test]
    fn whisper_catalog_has_valid_hashes_and_sizes() {
        let mut ids = std::collections::HashSet::new();
        for spec in WHISPER_MODELS {
            assert!(ids.insert(spec.id), "duplicate id: {}", spec.id);
            assert!(spec.download_url.starts_with("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/"));
            assert_eq!(spec.sha256.len(), 64);
            assert!(spec.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(spec.size_label.ends_with("MB"));
            assert!(spec.expected_bytes > 10_000_000);
        }
        assert!(AppConfig::delete_whisper_model("base-q5_1").is_err());
        assert!(AppConfig::is_whisper_model_downloaded("base-q5_1"));
    }

    #[test]
    fn legacy_voice_live_migrates_to_speech_mode() {
        let tmp = std::env::temp_dir().join("glide_test_legacy_voice.json");
        fs::write(&tmp, r#"{"provider":"gemini","voice_live":true}"#).unwrap();
        let loaded = AppConfig::load_from(&tmp);
        let _ = fs::remove_file(&tmp);
        assert_eq!(loaded.speech_mode, SpeechMode::GeminiLive);
        assert!(loaded.voice_live);
    }

    #[test]
    fn new_people_start_with_openrouter_and_others_keep_their_ai() {
        let new = AppConfig::default();
        assert_eq!((new.provider, new.model.as_str()), (Provider::OpenRouter, "openai/gpt-6.1-terra"));
        assert_eq!(Provider::ALL[0], Provider::OpenRouter);

        let tmp = std::env::temp_dir().join("glide_test_default_ai.json");
        for (raw, provider, model) in [
            (r#"{"provider":"gemini","model":"gemini-helium"}"#, Provider::Gemini, "gemini-helium"),
            (r#"{"setup_done":true}"#, Provider::Gemini, "gemini-helium"),
            (r#"{"provider":"openrouter"}"#, Provider::OpenRouter, "openai/gpt-6.1-terra"),
        ] {
            fs::write(&tmp, raw).unwrap();
            let cfg = AppConfig::load_from(&tmp);
            assert_eq!((cfg.provider, cfg.model.as_str()), (provider, model), "{raw}");
        }
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn an_ai_that_is_gone_must_be_chosen_again_and_the_rest_is_kept() {
        let tmp = std::env::temp_dir().join("glide_test_old_ai.json");
        for (id, name) in OLD_PROVIDERS.into_iter().chain([("someday", "the AI you used")]) {
            let raw = format!(
                r#"{{"provider":"{id}","model":"m","setup_done":true,"language":"sv","hotkey":"Alt+Space",
                   "review":"never","share_controls":true,"ollama_base_url":"http://127.0.0.1:1/v1",
                   "encrypted_keys":{{"{id}":"old","gemini":"kept"}}}}"#
            );
            fs::write(&tmp, raw).unwrap();
            let cfg = AppConfig::load_from(&tmp);
            assert_eq!(cfg.old_ai.as_deref(), Some(name));
            assert!(cfg.needs_setup());
            assert_eq!((cfg.language, cfg.hotkey.as_str()), (Language::Sv, "Alt+Space"));
            assert_eq!((cfg.review, cfg.share_controls), (ReviewMode::Matters, false));
            assert_eq!(cfg.encrypted_keys["gemini"], "kept");
            assert_eq!(cfg.encrypted_keys.contains_key(id), id == "someday");

            // Saving another setting first doesn't choose an AI for them.
            cfg.save_to(&tmp).unwrap();
            assert_eq!(AppConfig::load_from(&tmp).old_ai.as_deref(), Some(name));
        }
        fs::write(&tmp, r#"{"provider":"openai","setup_done":true}"#).unwrap();
        let cfg = AppConfig::load_from(&tmp);
        assert!(cfg.old_ai.is_none() && !cfg.needs_setup());
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn a_model_that_is_gone_is_replaced_when_settings_load() {
        let tmp = std::env::temp_dir().join("glide_test_main_model.json");
        for (provider, saved, expected) in [
            ("gemini", "gemini-2.5-flash", "gemini-3.5-flash-lite"),
            ("gemini", "gemini-4-neon", "gemini-4-neon"),
            ("openrouter", "openai/gpt-4.1-mini", "openai/gpt-6-luna"),
            ("claude", "", "claude-opus-5-6"),
            ("openai", "", "gpt-6.1-terra"),
        ] {
            fs::write(&tmp, format!(r#"{{"provider":"{provider}","model":"{saved}"}}"#)).unwrap();
            assert_eq!(AppConfig::load_from(&tmp).model, expected, "{provider} {saved}");
        }
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn every_live_model_on_the_list_is_explained() {
        for m in GEMINI_LIVE_MODELS {
            assert!(!gemini_live_model_note(m).is_empty(), "{m}");
            assert!(!OLD_GEMINI_LIVE_MODELS.contains(&m));
        }
    }

    #[test]
    fn a_retired_live_model_is_replaced_and_a_custom_one_kept() {
        let tmp = std::env::temp_dir().join("glide_test_live_model.json");
        for (saved, expected) in [
            ("gemini-2.5-flash-native-audio-preview-09-2025", "gemini-live-1"),
            ("models/gemini-2.0-flash-live-001", "gemini-live-1"),
            ("", "gemini-live-1"),
            ("gemini-4-live", "gemini-4-live"),
            ("gemini-live-duplex-1", "gemini-live-duplex-1"),
            ("my-own-live-model", "my-own-live-model"),
        ] {
            fs::write(
                &tmp,
                format!(r#"{{"speech_mode":"gemini_live","gemini_live_model":"{saved}"}}"#),
            )
            .unwrap();
            let loaded = AppConfig::load_from(&tmp);
            assert_eq!(loaded.gemini_live_model, expected, "saved {saved:?}");
            assert_eq!(loaded.speech_mode, SpeechMode::GeminiLive);
        }
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn explicit_speech_mode_overrides_legacy_flag() {
        let tmp = std::env::temp_dir().join("glide_test_explicit_speech.json");
        fs::write(
            &tmp,
            r#"{"provider":"openai","speech_mode":"gemini_stt","voice_live":true}"#,
        )
        .unwrap();
        let loaded = AppConfig::load_from(&tmp);
        let _ = fs::remove_file(&tmp);
        assert_eq!(loaded.speech_mode, SpeechMode::GeminiStt);
        assert!(!loaded.voice_live);
    }

    #[test]
    fn api_key_status_never_exposes_secret() {
        let mut cfg = AppConfig::default();
        cfg.set_api_key(Provider::Gemini, "AIza-secret-do-not-leak")
            .unwrap();
        let status = cfg.api_key_status(Provider::Gemini);
        assert_eq!(status, "Saved (encrypted)");
        assert!(!status.contains("AIza"));
        assert!(!status.contains("secret"));
    }

    #[test]
    fn a_key_from_another_service_is_neither_saved_nor_used() {
        let deepseek = format!("sk-{}", "0123456789abcdef".repeat(2));
        let mut cfg = AppConfig::default();
        for (provider, key) in [
            (Provider::Gemini, deepseek.as_str()),
            (Provider::Gemini, "sk-or-v1-test"),
            (Provider::Claude, "AIzaTest"),
            (Provider::OpenAi, "AQ.test"),
            (Provider::OpenAi, "sk-or-v1-test"),
            (Provider::OpenAi, "sk-ant-api03-test"),
            (Provider::OpenRouter, "sk-ant-api03-test"),
            (Provider::OpenRouter, "vck_test"),
            (Provider::Claude, "sk-or-v1-test"),
            (Provider::Claude, "sk-proj-test"),
        ] {
            let err = cfg.set_api_key(provider, key).unwrap_err();
            assert!(err.starts_with("Not saved."), "{err}");
            assert!(!err.contains(key), "the key is in the message");
            assert!(cfg.encrypted_keys.is_empty());
        }
        for (provider, key) in [
            (Provider::Gemini, "AIzaTest"),
            (Provider::Gemini, "AQ.test"),
            (Provider::OpenAi, "sk-proj-test"),
            (Provider::OpenRouter, "sk-or-v1-test"),
            (Provider::Claude, "sk-ant-api03-test"),
        ] {
            cfg.set_api_key(provider, key).unwrap();
            assert_eq!(cfg.api_key(provider).as_deref(), Some(key));
        }

        // Saved by an earlier version, which didn't look at the key.
        let cipher = glide_core::system::dpapi_encrypt(&deepseek).unwrap();
        cfg.encrypted_keys.insert("gemini".into(), cipher);
        assert_ne!(cfg.api_key(Provider::Gemini).as_deref(), Some(deepseek.as_str()));
        if cfg.api_key(Provider::Gemini).is_none() {
            assert_eq!(cfg.api_key_status(Provider::Gemini), "Wrong key");
        }
        let msg = cfg.missing_key_message(Provider::Gemini, "Settings → Voice");
        assert!(msg.contains("DeepSeek") && msg.contains("Settings → Voice"), "{msg}");
        assert!(!msg.contains(&deepseek));
    }

    #[test]
    fn provider_api_key_urls_are_valid_https() {
        for p in Provider::ALL {
            let (url, name) = p.api_key_url();
            assert!(glide_core::system::is_safe_https_url(url), "invalid URL for {p:?}: {url}");
            assert!(!name.is_empty());
        }
    }
}
