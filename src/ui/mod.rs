pub mod about;
pub mod color;
pub mod daw;
pub mod dialog;
pub mod drums;
pub mod effects;
pub mod keyboard;
pub mod curves;
pub mod kit;
pub mod kit_ui;
pub mod layout;
pub mod plugins;
pub mod finder;
pub mod settings;
pub mod stretch;
pub mod theme;
pub mod tune;
pub mod tune_clean;
pub mod tune_export;
pub mod waveform;
pub mod widgets;

/// A folder for display: the home folder shown as `~`.
pub fn home_short(p: &std::path::Path) -> String {
    match p.strip_prefix(crate::platform::home()) {
        Ok(r) if r.as_os_str().is_empty() => "~".into(),
        Ok(r) => format!("~{}{}", std::path::MAIN_SEPARATOR, r.display()),
        Err(_) => p.display().to_string(),
    }
}
