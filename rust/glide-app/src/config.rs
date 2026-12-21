//! Atomic configuration storage (`%APPDATA%\Glide\preferences.json`),
//! Windows DPAPI encrypted API key management, and saved workflows.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Provider {
    #[default]
    Gemini,
    OpenAi,
    DeepSeek,
    OpenRouter,
    TrustedRouter,
    Vercel,
    Custom,
    Ollama,
    Here,
}


impl Provider {
    pub const ALL: [Provider; 9] = [
        Provider::Gemini,
        Provider::OpenAi,
        Provider::DeepSeek,
        Provider::OpenRouter,
        Provider::TrustedRouter,
        Provider::Vercel,
        Provider::Custom,
        Provider::Ollama,
        Provider::Here,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenAi => "openai",
            Self::DeepSeek => "deepseek",
            Self::OpenRouter => "openrouter",
            Self::TrustedRouter => "trustedrouter",
            Self::Vercel => "vercel",
            Self::Custom => "custom",
            Self::Ollama => "ollama",
            Self::Here => "here",
        }
    }

    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Gemini => "Google Gemini",
            Self::OpenAi => "OpenAI",
            Self::DeepSeek => "DeepSeek",
            Self::OpenRouter => "OpenRouter",
            Self::TrustedRouter => "TrustedRouter",
            Self::Vercel => "Vercel AI Gateway",
            Self::Custom => "Custom OpenAI-compatible",
            Self::Ollama => "Ollama (local)",
            Self::Here => "On-device (llama-server)",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            // Only the server's owner knows what it calls its models.
            Self::Custom => "",
            Self::Here => "local",
            _ => crate::models::choices(self)[0].id,
        }
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::OpenAi => "https://api.openai.com/v1",
            Self::DeepSeek => "https://api.deepseek.com/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::TrustedRouter => "https://api.trustedrouter.com/v1",
            Self::Vercel => "https://ai-gateway.vercel.sh/v1",
            Self::Custom => "",
            Self::Ollama => "http://127.0.0.1:11434/v1",
            Self::Here => "http://127.0.0.1",
        }
    }

    pub fn needs_key(self) -> bool {
        !matches!(self, Self::Ollama | Self::Here)
    }

    pub fn env_key_name(self) -> Option<&'static str> {
        match self {
            Self::Gemini => Some("GEMINI_API_KEY"),
            Self::OpenAi => Some("OPENAI_API_KEY"),
            Self::DeepSeek => Some("DEEPSEEK_API_KEY"),
            Self::OpenRouter => Some("OPENROUTER_API_KEY"),
            Self::TrustedRouter => Some("TRUSTEDROUTER_API_KEY"),
            Self::Vercel => Some("AI_GATEWAY_API_KEY"),
            Self::Custom => Some("GLIDE_CUSTOM_API_KEY"),
            Self::Ollama | Self::Here => None,
        }
    }

    /// Official HTTPS dashboard URL and short display name where users can create an API key.
    pub fn api_key_url(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Gemini => Some(("https://aistudio.google.com/api-keys", "Google AI Studio")),
            Self::OpenAi => Some(("https://platform.openai.com/api-keys", "OpenAI Platform")),
            Self::DeepSeek => Some(("https://platform.deepseek.com/api_keys", "DeepSeek Platform")),
            Self::OpenRouter => Some(("https://openrouter.ai/keys", "OpenRouter")),
            Self::TrustedRouter => Some(("https://trustedrouter.com", "TrustedRouter")),
            Self::Vercel => Some(("https://vercel.com/dashboard", "Vercel Dashboard")),
            Self::Custom | Self::Ollama | Self::Here => None,
        }
    }
}

/// Whose key this looks like, when that clearly isn't `provider`. A key may only
/// be sent to the company it belongs to (PRODUCT.md AI-3). Unknown shapes pass,
/// and your own server can use any key.
fn foreign_key_owner(provider: Provider, key: &str) -> Option<&'static str> {
    if !provider.needs_key() || provider == Provider::Custom {
        return None;
    }
    let (owners, name): (&[Provider], &str) = if key.starts_with("AIza") || key.starts_with("AQ.") {
        (&[Provider::Gemini], "Google Gemini")
    } else if key.starts_with("sk-or-") {
        (&[Provider::OpenRouter], "OpenRouter")
    } else if key.starts_with("vck_") {
        (&[Provider::Vercel], "Vercel")
    } else if key.starts_with("sk-") && provider == Provider::Gemini {
        // Several services use this prefix, but Google doesn't.
        (&[], "another service, such as DeepSeek or OpenAI")
    } else {
        return None;
    };
    (!owners.contains(&provider)).then_some(name)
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
        "gemini-live-1" => "Recommended. Speaks Swedish, English and over 70 other languages.",
        "gemini-4-live" => "The version before, for comparison. Also speaks over 70 languages.",
        "gemini-live-duplex-1" => {
            "For talking, not for control: in our test it said it was working but never sent an action. Listens while it talks. Best in English. Google bills every minute the microphone is on, even in silence. It can’t take typed text, so that goes to your main AI. One picture of the screen a second at most."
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
    pub custom_base_url: String,
    pub ollama_base_url: String,
    pub local_model_path: String,
    pub review: ReviewMode,
    /// Opt-in setting (off by default, human-toggleable only in Settings):
    /// disables all approval prompts, focus/pixel/takeover pauses, and app/shell blocks on this PC.
    /// Stop / Esc cancellation, DPAPI key encryption, and process isolation always stay active.
    #[serde(default)]
    pub allow_all: bool,
    /// Opt-in setting (off by default, per SECURITY.md): share up to 48 sanitized UIA button/link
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
    pub detail: &'static str,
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
        detail: "Built-in · Fastest on CPU",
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
        detail: "Suggested · Much better Swedish, still fast",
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
        detail: "Higher precision Small",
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
        detail: "Very accurate · Slower on CPU",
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
        detail: "Best accuracy for size & speed",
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
        detail: "Near-full precision · Largest download",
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
            provider: Provider::Gemini,
            model: Provider::Gemini.default_model().to_string(),
            custom_base_url: String::new(),
            ollama_base_url: "http://127.0.0.1:11434/v1".to_string(),
            local_model_path: String::new(),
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
        let spec = find_whisper_spec(id).ok_or_else(|| "Unknown Whisper model.".to_string())?;
        if spec.bundled {
            return Err("Built-in Base model cannot be deleted.".to_string());
        }
        let p = Self::downloaded_whisper_path(spec);
        if p.exists() {
            fs::remove_file(&p).map_err(|e| format!("Could not delete model: {e}"))?;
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
        let Ok(raw) = fs::read_to_string(path) else {
            let mut cfg = Self::default();
            cfg.apply_env_defaults();
            return cfg;
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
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
        if self.custom_base_url.is_empty() {
            if let Ok(u) = std::env::var("GLIDE_CUSTOM_BASE_URL") {
                if !u.trim().is_empty() {
                    self.custom_base_url = u.trim().to_string();
                }
            }
        }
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
            fs::create_dir_all(parent).map_err(|e| format!("Could not create config dir: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Could not serialize config: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json.as_bytes()).map_err(|e| format!("Could not write config: {e}"))?;
        // Windows rename fails if target exists in some older layers; remove first if rename fails.
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp, path).map_err(|e| format!("Could not commit config: {e}"))?;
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
            Some(owner) => format!(
                "The key saved for {} is from {owner}. Paste a {} key in {place}.",
                provider.label(),
                provider.label()
            ),
            None => format!("Add your {} API key in {place} first.", provider.label()),
        }
    }

    pub fn api_key_status(&self, provider: Provider) -> String {
        if !provider.needs_key() {
            return "No key needed (local)".to_string();
        }
        if self.api_key(provider).is_none() && self.saved_foreign_owner(provider).is_some() {
            return "Wrong key".to_string();
        }
        if let Some(cipher) = self.encrypted_keys.get(provider.id()) {
            #[cfg(windows)]
            if glide_core::system::dpapi_decrypt(cipher)
                .is_ok_and(|p| !p.trim().is_empty())
            {
                return "Saved (encrypted)".to_string();
            }
            #[cfg(not(windows))]
            if !cipher.trim().is_empty() {
                return "Saved".to_string();
            }
        }
        if let Some(env_name) = provider.env_key_name() {
            if std::env::var(env_name).is_ok_and(|v| !v.trim().is_empty()) {
                return format!("From env {env_name}");
            }
            return format!("Missing ({env_name})");
        }
        "Missing".to_string()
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
        if let Some(env_name) = provider.env_key_name() {
            if let Ok(v) = std::env::var(env_name) {
                let t = v.trim();
                if !t.is_empty() && foreign_key_owner(provider, t).is_none() {
                    return Some(t.to_string());
                }
            }
        }
        None
    }

    pub fn set_api_key(&mut self, provider: Provider, plaintext: &str) -> Result<(), String> {
        let trimmed = plaintext.trim();
        if trimmed.is_empty() {
            self.encrypted_keys.remove(provider.id());
            return Ok(());
        }
        if let Some(owner) = foreign_key_owner(provider, trimmed) {
            return Err(format!(
                "Not saved. This key is from {owner}, not {}.",
                provider.label()
            ));
        }
        #[cfg(windows)]
        {
            let cipher = glide_core::system::dpapi_encrypt(trimmed)
                .map_err(|e| format!("DPAPI encrypt failed: {e}"))?;
            self.encrypted_keys.insert(provider.id().to_string(), cipher);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err("DPAPI key storage is only available on Windows".to_string())
        }
    }

    pub fn has_key_for(&self, provider: Provider) -> bool {
        !provider.needs_key() || self.api_key(provider).is_some()
    }

    pub fn effective_base_url(&self, provider: Provider) -> String {
        match provider {
            Provider::Custom => self.custom_base_url.trim().to_string(),
            Provider::Ollama => {
                let u = self.ollama_base_url.trim();
                if u.is_empty() {
                    Provider::Ollama.default_base_url().to_string()
                } else {
                    u.to_string()
                }
            }
            other => other.default_base_url().to_string(),
        }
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
    fn a_model_that_is_gone_is_replaced_when_settings_load() {
        let tmp = std::env::temp_dir().join("glide_test_main_model.json");
        for (provider, saved, expected) in [
            ("gemini", "gemini-2.5-flash", "gemini-3.5-flash-lite"),
            ("gemini", "gemini-4-neon", "gemini-4-neon"),
            ("deepseek", "deepseek-chat", "deepseek-flash"),
            ("custom", "gpt-4.1-mini", "gpt-4.1-mini"),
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
        assert_eq!(cfg.api_key_status(Provider::Ollama), "No key needed (local)");
        assert_eq!(cfg.api_key_status(Provider::Here), "No key needed (local)");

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
            (Provider::DeepSeek, "AIzaTest"),
            (Provider::OpenAi, "AQ.test"),
            (Provider::OpenAi, "sk-or-v1-test"),
            (Provider::DeepSeek, "vck_test"),
        ] {
            let err = cfg.set_api_key(provider, key).unwrap_err();
            assert!(err.starts_with("Not saved."), "{err}");
            assert!(!err.contains(key), "the key is in the message");
            assert!(cfg.encrypted_keys.is_empty());
        }
        for (provider, key) in [
            (Provider::Gemini, "AIzaTest"),
            (Provider::Gemini, "AQ.test"),
            (Provider::DeepSeek, deepseek.as_str()),
            (Provider::OpenAi, "sk-proj-test"),
            (Provider::OpenRouter, "sk-or-v1-test"),
            (Provider::Custom, "AIzaTest"),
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
            match p {
                Provider::Custom | Provider::Ollama | Provider::Here => {
                    assert!(p.api_key_url().is_none(), "unexpected key URL for {p:?}");
                }
                other => {
                    let (url, name) = other
                        .api_key_url()
                        .unwrap_or_else(|| panic!("missing key URL for {other:?}"));
                    assert!(
                        glide_core::system::is_safe_https_url(url),
                        "invalid URL for {other:?}: {url}"
                    );
                    assert!(!name.is_empty());
                }
            }
        }
    }
}
