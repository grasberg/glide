//! Atomic configuration storage (`%APPDATA%\Glide\preferences.json`),
//! Windows DPAPI encrypted API key management, and saved workflows.

use glide_core::lang::t;
use glide_core::tf;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// The one AI Glide uses. It hears, sees the screen, talks and asks for steps.
pub const LIVE_MODEL: &str = "gemini-live-1";
/// Where people make a key, and what Google calls the place.
pub const KEY_PAGE: (&str, &str) = ("https://aistudio.google.com/api-keys", "Google AI Studio");
const KEY_ID: &str = "gemini";
const KEY_ENV: &str = "GEMINI_API_KEY";

/// What the AI gets to see of a PC with several screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToShow {
    All,
    /// The one with the window in use.
    InUse,
    One(usize),
}

/// The key in the environment. It's taken out of there when Glide starts, or every
/// app that Glide opens would get it too.
static ENV_KEY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

fn key_from_environment() -> Option<String> {
    ENV_KEY.get().cloned().flatten()
}

/// Take the key out of the environment. Call it before anything else is started,
/// while there is only one thread.
pub fn take_key_from_environment() {
    ENV_KEY.get_or_init(|| {
        let key = std::env::var(KEY_ENV).ok();
        // Nothing else runs yet that could be reading the environment.
        unsafe { std::env::remove_var(KEY_ENV) };
        key
    });
}

/// Whose key this looks like, when that clearly isn't Google. A key may only be
/// sent to the company it belongs to (AI-3). Unknown shapes pass.
fn foreign_key_owner(key: &str) -> Option<&'static str> {
    if key.starts_with("sk-or-") {
        Some("OpenRouter")
    } else if key.starts_with("sk-ant-") {
        Some("Claude")
    } else if key.starts_with("vck_") {
        Some("Vercel")
    } else if key.starts_with("sk-") {
        Some(t("another service, such as OpenAI or DeepSeek", "en annan tjänst, till exempel OpenAI eller DeepSeek"))
    } else {
        None
    }
}

/// Earlier versions had several AIs, and speech that never left the PC. Someone
/// who didn't use Gemini Live has to choose it before anything goes to Google
/// (AI-5). Keys for the other AIs are of no use any more. Returns whether they
/// still have to choose.
fn from_several_ais(saved: &mut serde_json::Value) -> bool {
    let Some(saved) = saved.as_object_mut() else {
        return false;
    };
    if let Some(keys) = saved.get_mut("encrypted_keys").and_then(|k| k.as_object_mut()) {
        keys.retain(|id, _| id == KEY_ID);
    }
    let old = ["provider", "model", "speech_mode", "voice_live"].map(|name| saved.remove(name));
    let [_, _, speech, voice_live] = &old;
    let used_live = match speech {
        Some(speech) => speech == "gemini_live",
        None => voice_live.as_ref().is_some_and(|on| on == true),
    };
    old.iter().any(Option::is_some) && !used_live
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

    /// How long the pointer rests on something before it's clicked. What only shows
    /// up under a pointer needs a moment.
    pub fn rest(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Self::Slow => 260,
            Self::Normal => 110,
            Self::Fast => 70,
            Self::Instant => 40,
        })
    }

    /// The pause after each key when Glide writes.
    pub fn between_keys(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Self::Slow => 30,
            Self::Normal => 6,
            Self::Fast => 4,
            Self::Instant => 2,
        })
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

pub const GEMINI_LIVE_VOICES: [&str; 6] = [
    "Aoede", "Puck", "Kore", "Charon", "Fenrir", "Zephyr",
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
    /// This person used another AI before, and hasn't chosen Google yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub must_choose: bool,
    /// What to tell someone whose saved settings couldn't all be read.
    #[serde(skip)]
    pub load_note: Option<String>,
    pub review: ReviewMode,
    /// Opt-in setting (off by default, human-toggleable only in Settings):
    /// disables all approval prompts, focus/pixel/takeover pauses, and app/shell blocks on this PC.
    /// Stop / Esc cancellation, DPAPI key encryption, and process isolation always stay active.
    #[serde(default)]
    pub allow_all: bool,
    /// Open an app before the person has finished the sentence.
    #[serde(default = "default_true")]
    pub act_while_speaking: bool,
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
    /// Look at the screen with the window the person works in.
    #[serde(default = "default_true")]
    pub follow_screen: bool,
    /// Show the AI all screens, and not only that one. Nobody has been told that Google gets to see
    /// them as long as this is `None`, and then it doesn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_screens: Option<bool>,
    pub instructions: String,
    /// The key for Gemini, encrypted with DPAPI. Never stored in plaintext.
    pub encrypted_keys: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

fn default_gemini_live_voice() -> String {
    GEMINI_LIVE_VOICES[0].to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            setup_done: false,
            must_choose: false,
            load_note: None,
            review: ReviewMode::Matters,
            allow_all: false,
            act_while_speaking: true,
            gemini_live_voice: default_gemini_live_voice(),
            gemini_live_reply_audio: true,
            cursor_speed: CursorSpeed::Normal,
            overlay_style: OverlayStyle::Fairway,
            language: Language::Auto,
            hotkey: "Ctrl+Space".to_string(),
            mic_device: String::new(),
            open_at_login: false,
            screen_index: 0,
            follow_screen: true,
            all_screens: None,
            instructions: String::new(),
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

    /// What the person has chosen to show the AI, on a PC with so many screens.
    pub fn choose(&mut self, to_show: ToShow, screens: usize) {
        self.follow_screen = !matches!(to_show, ToShow::One(_));
        match to_show {
            ToShow::One(index) => self.screen_index = index.min(screens.saturating_sub(1)),
            // With only one, they haven't said anything about others.
            _ if screens < 2 => {}
            all_or_one => self.all_screens = Some(all_or_one == ToShow::All),
        }
    }

    /// Whether the AI gets to see all screens. Not when someone has chosen one.
    pub fn shows_all_screens(&self) -> bool {
        self.follow_screen && self.all_screens == Some(true)
    }

    pub fn data_dir() -> PathBuf {
        // A test never reads or writes what belongs to the person.
        if cfg!(test) {
            let p = std::env::temp_dir().join(format!("glide-test-{}", std::process::id()));
            let _ = fs::create_dir_all(&p);
            return p;
        }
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
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let mut saved: serde_json::Value = serde_json::from_str(raw).unwrap_or_default();
        let must_choose = from_several_ais(&mut saved);
        let mut unread = !saved.is_object();
        let mut cfg: Self = serde_json::from_value(saved.clone()).unwrap_or_else(|_| {
            unread = true;
            readable_settings(saved)
        });
        // Before anything is saved over it.
        if unread {
            cfg.load_note = Some(keep_unread_copy(path));
        }
        if must_choose {
            cfg.must_choose = true;
            cfg.setup_done = false;
            cfg.allow_all = false;
            // A new AI starts with questions, whatever the one before was allowed to do.
            if cfg.review == ReviewMode::Never {
                cfg.review = ReviewMode::Matters;
            }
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

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| tf!("Could not serialize config: {e}", "Inställningarna kunde inte skrivas om: {e}"))?;
        write_atomic(path, json.as_bytes()).map_err(|e| tf!("Could not save config: {e}", "Inställningarna kunde inte sparas: {e}"))
    }

    /// Whose key is saved, when it clearly isn't Google's.
    fn saved_foreign_owner(&self) -> Option<&'static str> {
        let plain = glide_core::system::dpapi_decrypt(self.encrypted_keys.get(KEY_ID)?);
        foreign_key_owner(plain.ok()?.trim())
    }

    /// What to tell someone when the AI can't be asked yet. Nothing goes to
    /// Google before this says that it's fine.
    pub fn ready_key(&self) -> Result<String, String> {
        if self.must_choose {
            return Err(t(
                "Glide only uses Google Gemini Live now. Open Settings → Google Gemini and press Save to start using it.",
                "Glide använder bara Google Gemini Live nu. Öppna Inställningar → Google Gemini och tryck på Spara för att börja använda den.",
            )
            .to_string());
        }
        self.api_key().ok_or_else(|| match self.saved_foreign_owner() {
            Some(owner) => tf!(
                "The saved key is from {owner}. Paste a key from Google in Settings → Google Gemini.",
                "Den sparade nyckeln är från {owner}. Klistra in en nyckel från Google i Inställningar → Google Gemini."
            ),
            None => t(
                "Add your API key from Google in Settings → Google Gemini first.",
                "Lägg till din API-nyckel från Google i Inställningar → Google Gemini först.",
            )
            .to_string(),
        })
    }

    /// Whether there is a key and where it comes from. Never the key itself.
    pub fn api_key_status(&self) -> String {
        let saved_valid = self
            .encrypted_keys
            .get(KEY_ID)
            .and_then(|c| glide_core::system::dpapi_decrypt(c).ok())
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty() && foreign_key_owner(k).is_none());
        if saved_valid.is_some() {
            return t("Saved (encrypted)", "Sparad (krypterad)").to_string();
        }
        let env_valid = key_from_environment()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty() && foreign_key_owner(k).is_none());
        if env_valid.is_some() {
            return tf!("From env {KEY_ENV}", "Från miljövariabeln {KEY_ENV}");
        }
        if self.saved_foreign_owner().is_some() {
            t("Wrong key", "Fel nyckel")
        } else {
            t("Missing", "Saknas")
        }
        .to_string()
    }

    /// The saved key, or else the one in the environment. A key that clearly
    /// belongs to another company is never returned, so it can't be sent.
    pub fn api_key(&self) -> Option<String> {
        let saved = self.encrypted_keys.get(KEY_ID).and_then(|c| glide_core::system::dpapi_decrypt(c).ok());
        [saved, key_from_environment()]
            .into_iter()
            .flatten()
            .map(|key| key.trim().to_string())
            .find(|key| !key.is_empty() && foreign_key_owner(key).is_none())
    }

    pub fn set_api_key(&mut self, plaintext: &str) -> Result<(), String> {
        let trimmed = plaintext.trim();
        if trimmed.is_empty() {
            self.encrypted_keys.remove(KEY_ID);
            return Ok(());
        }
        if trimmed.chars().any(char::is_control) {
            return Err(t(
                "Not saved. The key contains invalid control characters.",
                "Inte sparad. Nyckeln innehåller ogiltiga kontrolltecken.",
            )
            .to_string());
        }
        if let Some(owner) = foreign_key_owner(trimmed) {
            return Err(tf!(
                "Not saved. This key is from {owner}, not Google.", "Inte sparad. Nyckeln är från {owner}, inte Google."
            ));
        }
        let cipher = glide_core::system::dpapi_encrypt(trimmed)
            .map_err(|e| tf!("DPAPI encrypt failed: {e}", "Nyckeln kunde inte krypteras: {e}"))?;
        self.encrypted_keys.insert(KEY_ID.to_string(), cipher);
        Ok(())
    }

    /// Whether Glide opens with setup, because there is no AI to ask.
    pub fn needs_setup(&self) -> bool {
        !self.setup_done && (self.must_choose || self.api_key().is_none())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkflowStore {
    pub items: BTreeMap<String, Vec<glide_core::validate::Step>>,
}

impl WorkflowStore {
    pub fn load() -> Self {
        Self::load_from(&AppConfig::workflows_path())
    }

    /// One that can't be read never takes the others with it. The file is kept as it was,
    /// since the next save writes over it.
    fn load_from(path: &PathBuf) -> Self {
        #[derive(Deserialize)]
        struct Unread {
            items: BTreeMap<String, serde_json::Value>,
        }
        let Ok(raw) = fs::read_to_string(path) else { return Self::default() };
        let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let all = serde_json::from_str::<Unread>(raw).map(|all| all.items);
        let mut lost = all.is_err();
        let mut items = BTreeMap::new();
        for (name, steps) in all.unwrap_or_default() {
            match serde_json::from_value::<Vec<glide_core::validate::Step>>(steps) {
                Ok(mut parsed) => {
                    let ok = glide_core::validate::validate_steps_with_options(&mut parsed, false, false).is_ok()
                        && !parsed.iter().any(|s| matches!(s.action.as_str(), "click" | "double_click" | "right_click" | "drag"));
                    if ok {
                        items.insert(name, parsed);
                    } else {
                        lost = true;
                    }
                }
                Err(_) => lost = true,
            }
        }
        if lost {
            let _ = fs::copy(path, path.with_extension("unread.json"));
        }
        Self { items }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = AppConfig::workflows_path();
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(&path, json.as_bytes())
    }
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.{}.{}.tmp",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("glide"),
        std::process::id(),
        n
    );
    let tmp = path.with_file_name(tmp_name);
    {
        let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    if let Err(e) = replace_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn replace_file(tmp: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
    fs::rename(tmp, dst).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workflow_that_cant_be_read_doesnt_take_the_others() {
        let whole = r#"{"items": {"good": [{"action": "press", "text": "enter"}], "bad": [{"action": 7}]}}"#;
        let file = File::new("workflows", whole);
        let read = WorkflowStore::load_from(&file.0);
        assert_eq!(read.items.keys().collect::<Vec<_>>(), ["good"]);
        let copy = file.0.with_extension("unread.json");
        assert_eq!(fs::read_to_string(&copy).unwrap(), whole, "and the file is kept");
        let _ = fs::remove_file(copy);
    }

    /// A settings file of its own for each test.
    struct File(PathBuf);

    impl File {
        fn new(name: &str, raw: &str) -> Self {
            let path = std::env::temp_dir().join(format!("glide_{name}_{}.json", std::process::id()));
            fs::write(&path, raw).unwrap();
            Self(path)
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn a_key_is_saved_encrypted_and_read_back() {
        let mut cfg = AppConfig::default();
        cfg.set_api_key(" AIza-test-12345 ").unwrap();
        assert!(!cfg.encrypted_keys["gemini"].contains("test-12345"));
        let file = File::new("roundtrip", "");
        cfg.save_to(&file.0).unwrap();
        let loaded = AppConfig::load_from(&file.0);
        assert_eq!(loaded.api_key().as_deref(), Some("AIza-test-12345"));
        assert_eq!(loaded.ready_key().as_deref(), Ok("AIza-test-12345"));
        let status = loaded.api_key_status();
        assert_eq!(status, "Saved (encrypted)");
    }

    #[test]
    fn one_unreadable_setting_never_takes_the_others_with_it() {
        let dir = std::env::temp_dir().join(format!("glide_unread_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (path, copy) = (dir.join("preferences.json"), dir.join("preferences.unread.json"));
        let mut cfg = AppConfig {
            setup_done: true,
            instructions: "Kort svar".into(),
            screen_index: 1,
            ..Default::default()
        };
        cfg.set_api_key("AIza-test-12345").unwrap();
        cfg.save_to(&path).unwrap();
        assert!(AppConfig::load_from(&path).load_note.is_none());
        assert!(!copy.exists());

        let mut saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        saved["cursor_speed"] = "warp".into();
        saved["review"] = "sometimes".into();
        saved["allow_all"] = "yes".into();
        let newer = saved.to_string();
        fs::write(&path, &newer).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.instructions, "Kort svar");
        assert_eq!(loaded.screen_index, 1);
        assert_eq!(loaded.api_key().as_deref(), Some("AIza-test-12345"));
        assert_eq!(loaded.cursor_speed, CursorSpeed::Normal);
        assert_eq!(loaded.review, ReviewMode::Matters);
        assert!(!loaded.allow_all && !loaded.needs_setup());
        assert!(loaded.load_note.is_some_and(|n| n.contains("preferences.unread.json")));
        assert_eq!(fs::read_to_string(&copy).unwrap(), newer);

        // Half a file, as after a power cut.
        fs::write(&path, &newer[..newer.len() / 2]).unwrap();
        let loaded = AppConfig::load_from(&path);
        assert!(loaded.load_note.is_some() && !loaded.setup_done);
        assert_eq!(fs::read_to_string(&copy).unwrap(), newer[..newer.len() / 2]);
        fs::remove_dir_all(&dir).unwrap();
        assert!(AppConfig::load_from(&path).load_note.is_none(), "a first start isn't a problem");
    }

    /// Settings from 2.2, with the voice either at Google already or somewhere else.
    #[test]
    fn nobody_is_moved_to_google_without_choosing_it() {
        let key = glide_core::system::dpapi_encrypt("AIza-test-12345").unwrap();
        for (voice, chosen) in [
            (r#""speech_mode":"gemini_live","voice_live":true,"#, true),
            (r#""voice_live":true,"#, true),
            (r#""speech_mode":"local_whisper","voice_live":false,"#, false),
            (r#""speech_mode":"gemini_stt","voice_live":true,"#, false),
            ("", false),
        ] {
            let file = File::new("moved", &format!(
                r#"{{{voice}"provider":"openrouter","model":"m","setup_done":true,"language":"sv","hotkey":"Alt+Space",
                   "review":"never","share_controls":true,"whisper_model":"small-q5_1","live_video_fps":4,
                   "encrypted_keys":{{"openrouter":"old","claude":"old","gemini":"{key}"}}}}"#
            ));
            let cfg = AppConfig::load_from(&file.0);
            assert!(cfg.load_note.is_none(), "{voice}");
            assert_eq!((cfg.language, cfg.hotkey.as_str()), (Language::Sv, "Alt+Space"));
            assert_eq!(cfg.encrypted_keys.keys().collect::<Vec<_>>(), ["gemini"]);
            assert_eq!(cfg.needs_setup(), !chosen, "{voice}");
            assert_eq!(cfg.ready_key().is_ok(), chosen, "{voice}");
            assert_eq!(cfg.review == ReviewMode::Never, chosen, "{voice}");

            // Saving another setting first doesn't choose it for them.
            cfg.save_to(&file.0).unwrap();
            assert_eq!(AppConfig::load_from(&file.0).ready_key().is_ok(), chosen, "{voice}");
        }
        let file = File::new("new", r#"{"setup_done":true}"#);
        assert!(!AppConfig::load_from(&file.0).must_choose);
    }

    #[test]
    fn a_key_from_another_service_is_neither_saved_nor_used() {
        let deepseek = format!("sk-{}", "0123456789abcdef".repeat(2));
        let mut cfg = AppConfig::default();
        for key in [deepseek.as_str(), "sk-or-v1-test", "sk-ant-api03-test", "sk-proj-test", "vck_test"] {
            let err = cfg.set_api_key(key).unwrap_err();
            assert!(err.starts_with("Not saved."), "{err}");
            assert!(!err.contains(key), "the key is in the message");
            assert!(cfg.encrypted_keys.is_empty());
        }
        for key in ["AIzaTest", "AQ.test"] {
            cfg.set_api_key(key).unwrap();
            assert_eq!(cfg.api_key().as_deref(), Some(key));
        }

        // Saved by an earlier version, which didn't look at the key.
        let cipher = glide_core::system::dpapi_encrypt(&deepseek).unwrap();
        cfg.encrypted_keys.insert("gemini".into(), cipher);
        assert_ne!(cfg.api_key().as_deref(), Some(deepseek.as_str()));
        if let Err(msg) = cfg.ready_key() {
            assert_eq!(cfg.api_key_status(), "Wrong key");
            assert!(msg.contains("DeepSeek") && !msg.contains(&deepseek), "{msg}");
        }
        assert!(glide_core::system::is_safe_https_url(KEY_PAGE.0));
    }
}
