use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "macos")]
mod macos;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionPayload {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub editable: bool,
    pub app_name: String,
}

#[derive(Debug, Clone)]
pub enum SelectionSignal {
    Selected(SelectionPayload),
    /// A real click outside PickBar (left/right button): dismisses both the
    /// floating toolbar and the unpinned result popup.
    OutsideClick,
    /// Mouse-wheel / trackpad scrolling outside PickBar: dismisses the floating
    /// toolbar only, so the translation result popup stays on screen while the
    /// user scrolls through other apps.
    ScrollOutside,
    /// Escape pressed (used to cancel an active capture overlay on macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Escape,
}

pub struct SelectionControl {
    pub enabled: Arc<AtomicBool>,
    pub excluded_apps: Arc<Mutex<Vec<String>>>,
}

impl SelectionControl {
    pub fn new(enabled: bool, excluded_apps: Vec<String>) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            excluded_apps: Arc::new(Mutex::new(excluded_apps)),
        }
    }
}

/// Filter out whitespace-only, overly long, or single punctuation noise.
pub fn normalize_selected_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let char_count = trimmed.chars().count();
    if char_count == 1 && !trimmed.chars().next().unwrap().is_alphanumeric() {
        return None;
    }
    if char_count > 6000 {
        let truncated: String = trimmed.chars().take(6000).collect();
        return Some(truncated);
    }
    Some(trimmed.to_string())
}

pub fn start_listener(
    control: Arc<SelectionControl>,
    on_signal: Arc<dyn Fn(SelectionSignal) + Send + Sync + 'static>,
) {
    #[cfg(target_os = "windows")]
    windows::start_listener(control, on_signal);

    #[cfg(target_os = "macos")]
    macos::start_listener(control, on_signal);

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (control, on_signal);
    }
}

pub fn stop_listener() {
    #[cfg(target_os = "windows")]
    windows::stop_listener();

    #[cfg(target_os = "macos")]
    macos::stop_listener();
}

pub fn capture_selection_now() -> Option<SelectionPayload> {
    #[cfg(target_os = "windows")]
    {
        windows::capture_selection_now()
    }
    #[cfg(target_os = "macos")]
    {
        macos::capture_selection_now()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

pub fn paste_replacement(text: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows::paste_replacement(text)
    }
    #[cfg(target_os = "macos")]
    {
        macos::paste_replacement(text)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = text;
        Err("当前平台暂不支持原位粘贴".to_string())
    }
}

/// Sanitized lifecycle log shared by the macOS listener and the app callback.
pub fn debug_log(msg: &str) {
    #[cfg(target_os = "macos")]
    macos::debug_log(msg);

    #[cfg(not(target_os = "macos"))]
    let _ = msg;
}

pub fn has_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_accessibility_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

pub fn prompt_accessibility_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::prompt_accessibility_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

pub fn is_system_tcc_dialog_visible() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::is_system_tcc_dialog_visible()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn external_pid_at_last_outside_click() -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        macos::external_pid_at_last_outside_click()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn last_selection_source_pid() -> Option<i32> {
    #[cfg(target_os = "macos")]
    {
        macos::last_selection_source_pid()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn present_macos_permission_alert(
    app: &tauri::AppHandle,
    title: &str,
    message: &str,
    pane_url: &str,
) {
    #[cfg(target_os = "macos")]
    {
        let title_owned = title.to_string();
        let msg_owned = message.to_string();
        let url_owned = pane_url.to_string();
        let _ = app.run_on_main_thread(move || {
            macos::show_native_permission_alert_on_main_thread(
                &title_owned,
                &msg_owned,
                &url_owned,
            );
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, title, message, pane_url);
    }
}
