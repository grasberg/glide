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
            Self::Gemini => "gemini-2.5-flash",
            Self::OpenAi => "gpt-4.1-mini",
            Self::DeepSeek => "deepseek-chat",
            Self::OpenRouter => "google/gemini-2.5-flash",
            Self::TrustedRouter => "openai/gpt-4.1-mini",
            Self::Vercel => "openai/gpt-4.1-mini",
            Self::Custom => "gpt-4.1-mini",
            Self::Ollama => "qwen2.5vl:7b",
            Self::Here => "local",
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

    /// Resolve API key for a provider: encrypted DPAPI store first, then environment variable.
    pub fn api_key(&self, provider: Provider) -> Option<String> {
        if let Some(cipher) = self.encrypted_keys.get(provider.id()) {
            #[cfg(windows)]
            if let Ok(plain) = glide_core::system::dpapi_decrypt(cipher) {
                let t = plain.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
        }
        if let Some(env_name) = provider.env_key_name() {
            if let Ok(v) = std::env::var(env_name) {
                let t = v.trim();
                if !t.is_empty() {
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
}
