use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Small bootstrap file stored in `%APPDATA%\VoiceFlow\bootstrap.toml` so the user's
/// chosen data directory and model directory persist across restarts without keeping
/// large files on the system drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapPaths {
    pub data_dir: PathBuf,
    pub model_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecordingMode {
    PushToTalk,
    #[default]
    Toggle,
}

impl RecordingMode {
    pub fn label(self) -> &'static str {
        match self {
            RecordingMode::PushToTalk => "Push-to-Talk",
            RecordingMode::Toggle => "Toggle Recording",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LanguageMode {
    #[default]
    Auto,
    Persian,
    English,
}

impl LanguageMode {
    pub fn tinyasr_langs(self) -> &'static [&'static str] {
        match self {
            LanguageMode::Auto => &["en", "fa"],
            LanguageMode::Persian => &["fa"],
            LanguageMode::English => &["en"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InsertMethod {
    #[default]
    UnicodeInput,
    ClipboardPaste,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppTheme {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub recording_mode: RecordingMode,
    pub language_mode: LanguageMode,
    pub record_hotkey: String,
    pub copy_last_hotkey: String,
    pub escape_to_cancel: bool,
    pub auto_stop_on_silence: bool,
    pub silence_timeout_secs: u32,
    pub selected_microphone: Option<String>,
    pub auto_insert_text: bool,
    pub live_insert_while_speaking: bool,
    pub insert_method: InsertMethod,
    pub auto_copy_clipboard: bool,
    pub restore_clipboard_after_paste: bool,
    pub append_trailing_space: bool,
    pub show_floating_widget: bool,
    pub widget_position: Option<(i32, i32)>,
    pub launch_at_startup: bool,
    pub minimize_to_tray_on_close: bool,
    pub start_minimized: bool,
    pub model_dir: PathBuf,
    pub data_dir: PathBuf,
    pub asr_threads: usize,
    pub beam_size: usize,
    pub low_cpu_mode: bool,
    pub theme: AppTheme,
}

impl Default for Config {
    fn default() -> Self {
        let default_threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(1, 4))
            .unwrap_or(2);
        Self {
            recording_mode: RecordingMode::Toggle,
            language_mode: LanguageMode::Auto,
            record_hotkey: "Ctrl+Shift+Space".to_string(),
            copy_last_hotkey: "Ctrl+Shift+C".to_string(),
            escape_to_cancel: true,
            auto_stop_on_silence: true,
            silence_timeout_secs: 10,
            selected_microphone: None,
            auto_insert_text: true,
            live_insert_while_speaking: true,
            insert_method: InsertMethod::UnicodeInput,
            auto_copy_clipboard: true,
            restore_clipboard_after_paste: true,
            append_trailing_space: false,
            show_floating_widget: true,
            widget_position: None,
            launch_at_startup: false,
            minimize_to_tray_on_close: true,
            start_minimized: false,
            model_dir: default_model_dir(),
            data_dir: default_data_dir(),
            asr_threads: default_threads,
            beam_size: 4,
            low_cpu_mode: false,
            theme: AppTheme::Dark,
        }
    }
}

pub fn bootstrap_config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("VoiceFlow"));
    base.join("VoiceFlow").join("bootstrap.toml")
}

pub fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("VoiceFlow"));
    base.join("VoiceFlow").join("data")
}

pub fn default_model_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("VoiceFlow"));
    base.join("VoiceFlow").join("models")
}

impl Config {
    pub fn config_file_in(data_dir: &Path) -> PathBuf {
        data_dir.join("config.toml")
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.data_dir.join("recordings")
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("voiceflow.db")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.data_dir)
            .with_context(|| format!("Failed to create data directory: {}", self.data_dir.display()))?;
        fs::create_dir_all(self.recordings_dir())?;
        fs::create_dir_all(self.temp_dir())?;
        fs::create_dir_all(self.logs_dir())?;
        fs::create_dir_all(&self.model_dir)
            .with_context(|| format!("Failed to create model directory: {}", self.model_dir.display()))?;
        Ok(())
    }

    pub fn load() -> Self {
        let bootstrap_path = bootstrap_config_path();
        let bootstrap: Option<BootstrapPaths> = fs::read_to_string(&bootstrap_path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok());

        let (data_dir, model_dir) = match bootstrap {
            Some(b) => (b.data_dir, b.model_dir),
            None => (default_data_dir(), default_model_dir()),
        };

        let config_path = Self::config_file_in(&data_dir);
        let mut cfg = fs::read_to_string(&config_path)
            .ok()
            .and_then(|s| toml::from_str::<Config>(&s).ok())
            .unwrap_or_default();

        // Bootstrap pointers are authoritative for storage locations so switching drives persists.
        cfg.data_dir = data_dir;
        cfg.model_dir = model_dir;

        // Clamp numeric settings to safe bounds.
        cfg.silence_timeout_secs = cfg.silence_timeout_secs.clamp(3, 60);
        cfg.asr_threads = cfg.asr_threads.clamp(1, 16);
        cfg.beam_size = match cfg.beam_size {
            1 => 1,
            2 => 2,
            _ => 4,
        };

        let _ = cfg.ensure_dirs();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<()> {
        let _ = fs::create_dir_all(&self.data_dir);

        // Save bootstrap pointer
        let bootstrap_path = bootstrap_config_path();
        if let Some(parent) = bootstrap_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bootstrap = BootstrapPaths {
            data_dir: self.data_dir.clone(),
            model_dir: self.model_dir.clone(),
        };
        let boot_toml = toml::to_string_pretty(&bootstrap)?;
        atomic_write(&bootstrap_path, boot_toml.as_bytes())?;

        // Save main config inside the selected data directory
        let cfg_path = Self::config_file_in(&self.data_dir);
        let cfg_toml = toml::to_string_pretty(self)?;
        atomic_write(&cfg_path, cfg_toml.as_bytes())?;

        Ok(())
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Returns true if the string contains Persian/Arabic script characters.
pub fn contains_rtl(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        )
    })
}

/// Formats a duration in seconds as `MM:SS` or `H:MM:SS`.
pub fn format_duration(secs: f32) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Formats byte count into human-readable MB/KB.
pub fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_persian_rtl_and_english_ltr() {
        assert!(contains_rtl("سلام دنیا"));
        assert!(contains_rtl("Hello سلام"));
        assert!(contains_rtl("نیم‌فاصله"));
        assert!(!contains_rtl("Hello world 123!"));
        assert!(!contains_rtl(""));
    }

    #[test]
    fn formats_durations_and_bytes() {
        assert_eq!(format_duration(0.0), "00:00");
        assert_eq!(format_duration(9.9), "00:09");
        assert_eq!(format_duration(65.0), "01:05");
        assert_eq!(format_duration(3661.0), "1:01:01");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
    }

    #[test]
    fn config_round_trips_toml() {
        let mut cfg = Config::default();
        cfg.silence_timeout_secs = 10;
        cfg.recording_mode = RecordingMode::PushToTalk;
        cfg.language_mode = LanguageMode::Auto;
        cfg.model_dir = PathBuf::from(r"D:\VoiceFlowModels");
        cfg.data_dir = PathBuf::from(r"E:\VoiceFlowData");

        let serialized = toml::to_string_pretty(&cfg).expect("serialize");
        let parsed: Config = toml::from_str(&serialized).expect("deserialize");
        assert_eq!(parsed.silence_timeout_secs, 10);
        assert_eq!(parsed.recording_mode, RecordingMode::PushToTalk);
        assert_eq!(parsed.model_dir, PathBuf::from(r"D:\VoiceFlowModels"));
        assert_eq!(parsed.data_dir, PathBuf::from(r"E:\VoiceFlowData"));
    }
}
