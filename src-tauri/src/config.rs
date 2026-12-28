use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    Doubao,
    Bilibili,
    OpenAiCompatible,
}

impl Default for BackendKind {
    fn default() -> Self {
        Self::Doubao
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DoubaoTransport {
    /// Try pure HTTP first (0 background browser); auto-fallback to on-demand WebView on risk control, auto-destroyed when idle.
    Auto,
    /// Strict pure HTTP only (never spawns a signing WebView).
    PureHttpOnly,
    /// Always use on-demand hidden WebView fetch (auto-destroyed after idle timeout).
    OnDemandWebView,
}

impl Default for DoubaoTransport {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenAiConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
}

impl Default for OpenAiConfig {
    fn default() -> Self {
        Self {
            base_url: "https://ark.cn-beijing.volces.com/api/v3".to_string(),
            api_key: String::new(),
            model: "doubao-seed-1-6-flash-250615".to_string(),
        }
    }
}

fn default_capture_shortcut() -> String {
    "Alt+S".to_string()
}

fn default_input_shortcut() -> String {
    "Alt+Q".to_string()
}

fn default_tts_voice() -> String {
    "auto".to_string()
}

fn default_bilibili_model() -> String {
    "Index-Translate-35B-A3B".to_string()
}

fn default_capture_action() -> String {
    "choose".to_string()
}

pub const DEFAULT_RESULT_WIDTH: f64 = 480.0;
pub const DEFAULT_RESULT_HEIGHT: f64 = 400.0;
pub const MIN_RESULT_WIDTH: f64 = 360.0;
pub const MAX_RESULT_WIDTH: f64 = 3200.0;
pub const MIN_RESULT_HEIGHT: f64 = 200.0;
pub const MAX_RESULT_HEIGHT: f64 = 3600.0;

pub fn normalize_result_dimension(raw: Option<f64>, default: f64, min: f64, max: f64) -> f64 {
    raw.filter(|v| v.is_finite())
        .unwrap_or(default)
        .round()
        .clamp(min, max)
}

/// What happens right after the user finishes a screenshot region selection:
/// `choose` keeps the action bar (original behavior), while the `ocr_*` values
/// auto-run that vision action immediately without showing the bar.
pub fn normalize_capture_default_action(raw: &str) -> String {
    match raw {
        "ocr_translate" | "ocr_extract" | "ocr_explain" => raw.to_string(),
        _ => default_capture_action(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    pub enabled: bool,
    pub backend: BackendKind,
    pub doubao_transport: DoubaoTransport,
    #[serde(default = "default_bilibili_model")]
    pub bilibili_model: String,
    pub default_target_lang: String,
    pub theme: String,
    pub shortcut: String,
    #[serde(default = "default_capture_shortcut")]
    pub capture_shortcut: String,
    #[serde(default = "default_capture_action")]
    pub capture_default_action: String,
    #[serde(default = "default_input_shortcut")]
    pub input_shortcut: String,
    #[serde(default = "default_tts_voice")]
    pub tts_voice: String,
    pub auto_launch: bool,
    pub enabled_actions: Vec<String>,
    pub excluded_apps: Vec<String>,
    pub openai: OpenAiConfig,
    #[serde(default)]
    pub custom_prompts: HashMap<String, String>,
    #[serde(default)]
    pub result_width: Option<f64>,
    #[serde(default)]
    pub result_height: Option<f64>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            backend: BackendKind::Doubao,
            doubao_transport: DoubaoTransport::Auto,
            bilibili_model: default_bilibili_model(),
            default_target_lang: "auto".to_string(),
            theme: "system".to_string(),
            shortcut: "Alt+D".to_string(),
            capture_shortcut: default_capture_shortcut(),
            capture_default_action: default_capture_action(),
            input_shortcut: default_input_shortcut(),
            tts_voice: default_tts_voice(),
            auto_launch: false,
            enabled_actions: vec![
                "translate".to_string(),
                "explain".to_string(),
                "summarize".to_string(),
                "search".to_string(),
                "polish".to_string(),
                "copy".to_string(),
            ],
            excluded_apps: vec![
                "keepass.exe".to_string(),
                "keepassxc.exe".to_string(),
                "1password.exe".to_string(),
                "bitwarden.exe".to_string(),
                "mstsc.exe".to_string(),
            ],
            openai: OpenAiConfig::default(),
            custom_prompts: HashMap::new(),
            result_width: Some(DEFAULT_RESULT_WIDTH),
            result_height: Some(DEFAULT_RESULT_HEIGHT),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DoubaoSession {
    pub cookies: HashMap<String, String>,
    pub device_id: String,
    pub web_id: String,
    pub fp: String,
    pub updated_at: u64,
}

impl DoubaoSession {
    pub fn is_logged_in(&self) -> bool {
        let has_sid = self
            .cookies
            .get("sessionid")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let has_sid_tt = self
            .cookies
            .get("sid_tt")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        has_sid || has_sid_tt
    }

    pub fn cookie_header(&self) -> String {
        let mut pairs: Vec<String> = self
            .cookies
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{}={}", k, v))
            .collect();
        pairs.sort();
        pairs.join("; ")
    }

    pub fn csrf_token(&self) -> String {
        self.cookies
            .get("passport_csrf_token")
            .or_else(|| self.cookies.get("passport_csrf_token_default"))
            .cloned()
            .unwrap_or_default()
    }

    pub fn ms_token(&self) -> String {
        self.cookies.get("msToken").cloned().unwrap_or_default()
    }

    pub fn effective_fp(&self) -> String {
        if !self.fp.is_empty() {
            return self.fp.clone();
        }
        self.cookies
            .get("s_v_web_id")
            .cloned()
            .unwrap_or_else(|| "verify_pickbar_default_fp".to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoubaoStatus {
    pub logged_in: bool,
    pub cookie_count: usize,
    pub login_window_open: bool,
    pub worker_window_alive: bool,
    pub last_channel: String,
    pub updated_at: u64,
}

fn config_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("Failed to resolve config dir: {}", e))?;
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create config dir: {}", e))?;
    }
    Ok(dir)
}

pub fn load_config(app: &AppHandle) -> AppConfig {
    let Ok(dir) = config_dir(app) else {
        return AppConfig::default();
    };
    let path = dir.join("config.json");
    let mut cfg = fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<AppConfig>(&s).ok())
        .unwrap_or_default();

    // Seamlessly migrate untouched v0.1.0 5-action default list to include search & speak
    let legacy_default = ["translate", "explain", "summarize", "polish", "copy"];
    if cfg.enabled_actions.len() == legacy_default.len()
        && cfg
            .enabled_actions
            .iter()
            .zip(legacy_default.iter())
            .all(|(a, b)| a == b)
    {
        cfg.enabled_actions = AppConfig::default().enabled_actions;
    }
    cfg.capture_default_action =
        normalize_capture_default_action(&cfg.capture_default_action);
    cfg.result_width = Some(normalize_result_dimension(
        cfg.result_width,
        DEFAULT_RESULT_WIDTH,
        MIN_RESULT_WIDTH,
        MAX_RESULT_WIDTH,
    ));
    cfg.result_height = Some(normalize_result_dimension(
        cfg.result_height,
        DEFAULT_RESULT_HEIGHT,
        MIN_RESULT_HEIGHT,
        MAX_RESULT_HEIGHT,
    ));
    cfg
}

pub fn save_config(app: &AppHandle, cfg: &AppConfig) -> Result<(), String> {
    let dir = config_dir(app)?;
    let path = dir.join("config.json");
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

pub fn load_doubao_session(app: &AppHandle) -> DoubaoSession {
    let Ok(dir) = config_dir(app) else {
        return DoubaoSession::default();
    };
    let path = dir.join("doubao_session.json");
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<DoubaoSession>(&s).ok())
        .unwrap_or_default()
}

pub fn save_doubao_session(app: &AppHandle, session: &DoubaoSession) -> Result<(), String> {
    let dir = config_dir(app)?;
    let path = dir.join("doubao_session.json");
    let json = serde_json::to_string_pretty(session).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
}

pub fn clear_doubao_session(app: &AppHandle) -> Result<(), String> {
    let dir = config_dir(app)?;
    let path = dir.join("doubao_session.json");
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_default_action_defaults_to_choose_for_legacy_configs() {
        let mut legacy = serde_json::to_value(AppConfig::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("captureDefaultAction");
        let parsed: AppConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.capture_default_action, "choose");
    }

    #[test]
    fn capture_default_action_normalizes_unknown_values() {
        assert_eq!(normalize_capture_default_action("ocr_translate"), "ocr_translate");
        assert_eq!(normalize_capture_default_action("ocr_extract"), "ocr_extract");
        assert_eq!(normalize_capture_default_action("ocr_explain"), "ocr_explain");
        assert_eq!(normalize_capture_default_action("choose"), "choose");
        assert_eq!(normalize_capture_default_action("bogus"), "choose");
    }

    #[test]
    fn result_dimension_normalizes_defaults_and_bounds() {
        let def = AppConfig::default();
        assert_eq!(def.result_width, Some(DEFAULT_RESULT_WIDTH));
        assert_eq!(def.result_height, Some(DEFAULT_RESULT_HEIGHT));

        assert_eq!(
            normalize_result_dimension(None, DEFAULT_RESULT_WIDTH, MIN_RESULT_WIDTH, MAX_RESULT_WIDTH),
            DEFAULT_RESULT_WIDTH
        );
        assert_eq!(
            normalize_result_dimension(Some(f64::NAN), DEFAULT_RESULT_HEIGHT, MIN_RESULT_HEIGHT, MAX_RESULT_HEIGHT),
            DEFAULT_RESULT_HEIGHT
        );
        assert_eq!(
            normalize_result_dimension(Some(120.4), DEFAULT_RESULT_WIDTH, MIN_RESULT_WIDTH, MAX_RESULT_WIDTH),
            MIN_RESULT_WIDTH
        );
        assert_eq!(
            normalize_result_dimension(Some(9999.0), DEFAULT_RESULT_HEIGHT, MIN_RESULT_HEIGHT, MAX_RESULT_HEIGHT),
            MAX_RESULT_HEIGHT
        );
        assert_eq!(
            normalize_result_dimension(Some(540.6), DEFAULT_RESULT_WIDTH, MIN_RESULT_WIDTH, MAX_RESULT_WIDTH),
            541.0
        );
    }
}
