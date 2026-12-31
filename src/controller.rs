use crate::asr_engine::{AsrCommand, AsrUpdate, run_live_session};
use crate::audio::{ActiveRecording, AudioPlayer, list_input_devices};
use crate::config::{AppTheme, Config, InsertMethod, LanguageMode, RecordingMode};
use crate::history::{HistoryDb, HistoryEntry, export_audio_file};
use crate::model_manager::{self, ModelStatus};
use crate::text_output;
use crate::windows_integration::{
    PlatformBridge, PlatformEvent, open_folder_in_explorer, pick_folder_dialog,
    reveal_file_in_explorer, save_wav_dialog, set_launch_at_startup, set_window_visible,
};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Instant;
use tinyasr::Models;
use tracing::{error, info, warn};

#[derive(Debug, Clone, PartialEq)]
pub enum RecordingState {
    Idle,
    Recording {
        elapsed_secs: f32,
        level: f32,
        silence_secs: f32,
        silence_timeout_secs: u32,
        auto_stop_on_silence: bool,
        committed: String,
        open: String,
        tail: String,
        detected_lang: String,
    },
    Finalizing,
}

impl RecordingState {
    pub fn is_recording(&self) -> bool {
        matches!(self, RecordingState::Recording { .. })
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            RecordingState::Recording { .. } | RecordingState::Finalizing
        )
    }

    /// Returns remaining seconds before automatic silence stop when within the warning window.
    pub fn silence_warning_remaining(&self) -> Option<f32> {
        match self {
            RecordingState::Recording {
                silence_secs,
                silence_timeout_secs,
                auto_stop_on_silence,
                ..
            } if *auto_stop_on_silence => {
                let timeout = *silence_timeout_secs as f32;
                let warn_after = (timeout - 5.0).max(2.0);
                if *silence_secs >= warn_after {
                    Some((timeout - *silence_secs).max(0.0))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn live_preview(&self) -> String {
        match self {
            RecordingState::Recording {
                committed,
                open,
                tail,
                ..
            } => {
                // Prefer stable `committed + open` (full-context pass) to avoid noisy greedy tail flicker;
                // only show `tail` while `open` is still empty.
                let tail_hint = if open.trim().is_empty() {
                    tail.as_str()
                } else {
                    ""
                };
                crate::asr_engine::combine_preview(committed, open, tail_hint)
            }
            _ => String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub version: u64,
    pub config: Config,
    pub model_status: ModelStatus,
    pub recording: RecordingState,
    pub history: Vec<HistoryEntry>,
    pub latest_entry: Option<HistoryEntry>,
    pub microphones: Vec<String>,
    pub playing_entry_id: Option<i64>,
    pub toast: Option<(String, bool)>, // (message, is_error)
    pub hotkey_warning: Option<String>,
    pub widget_visible: bool,
    pub main_visible: bool,
}

#[derive(Debug, Clone)]
pub enum WindowAction {
    ShowMain,
    ShowWidget,
    HideWidget,
    ResetWidgetPosition,
    Quit,
}

struct ActiveSessionHandle {
    asr_tx: Sender<AsrCommand>,
    recording: ActiveRecording,
    target_hwnd: isize,
    live_typed_text: String,
    last_committed_len: usize,
}

pub struct AppController {
    inner: Arc<Inner>,
}

struct Inner {
    state: Arc<Mutex<UiSnapshot>>,
    db: Mutex<HistoryDb>,
    models: Mutex<Option<Arc<Models>>>,
    active_session: Mutex<Option<ActiveSessionHandle>>,
    download_cancel: Mutex<Option<Arc<AtomicBool>>>,
    audio_player: AudioPlayer,
    platform: Mutex<Option<PlatformBridge>>,
    window_action_tx: Mutex<Option<Sender<WindowAction>>>,
    toast_seq: Arc<Mutex<u64>>,
    ptt_active: AtomicBool,
    ignore_next_release: AtomicBool,
}

impl AppController {
    pub fn new(config: Config) -> (Self, std::sync::mpsc::Receiver<PlatformEvent>) {
        let model_status = model_manager::inspect_model_dir(&config.model_dir);
        let db = HistoryDb::open(&config.db_path()).expect("Failed to open VoiceFlow history DB");
        let history = db.list(200).unwrap_or_default();
        let latest_entry = history.first().cloned();
        let microphones = list_input_devices();
        let widget_visible = config.show_floating_widget;
        let main_visible = !config.start_minimized;

        let (platform, event_rx) = PlatformBridge::start(
            config.record_hotkey.clone(),
            config.copy_last_hotkey.clone(),
            config.escape_to_cancel,
        );

        let snapshot = UiSnapshot {
            version: 1,
            config,
            model_status,
            recording: RecordingState::Idle,
            history,
            latest_entry,
            microphones,
            playing_entry_id: None,
            toast: None,
            hotkey_warning: None,
            widget_visible,
            main_visible,
        };

        let inner = Arc::new(Inner {
            state: Arc::new(Mutex::new(snapshot)),
            db: Mutex::new(db),
            models: Mutex::new(None),
            active_session: Mutex::new(None),
            download_cancel: Mutex::new(None),
            audio_player: AudioPlayer::new(),
            platform: Mutex::new(Some(platform)),
            window_action_tx: Mutex::new(None),
            toast_seq: Arc::new(Mutex::new(0)),
            ptt_active: AtomicBool::new(false),
            ignore_next_release: AtomicBool::new(false),
        });

        let controller = Self { inner };
        // Preload model asynchronously if already present on disk so first dictation is instant.
        if controller.snapshot().model_status.is_ready() {
            controller.load_model_in_background();
        }
        (controller, event_rx)
    }

    pub fn set_window_action_tx(&self, tx: Sender<WindowAction>) {
        *self.inner.window_action_tx.lock() = Some(tx);
    }

    pub fn snapshot(&self) -> UiSnapshot {
        self.inner.state.lock().clone()
    }

    pub fn version(&self) -> u64 {
        self.inner.state.lock().version
    }

    pub fn set_main_visible(&self, visible: bool) {
        self.inner.update(|s| s.main_visible = visible);
    }

    pub fn set_widget_visible_flag(&self, visible: bool) {
        self.inner.update(|s| {
            s.widget_visible = visible;
            s.config.show_floating_widget = visible;
            let _ = s.config.save();
        });
        self.inner.sync_tray();
    }

    pub fn show_main_window(&self) {
        if let Some(tx) = self.inner.window_action_tx.lock().as_ref() {
            let _ = tx.send(WindowAction::ShowMain);
        }
    }

    pub fn toggle_widget_visibility(&self) {
        let currently_visible = self.inner.state.lock().widget_visible;
        if let Some(tx) = self.inner.window_action_tx.lock().as_ref() {
            let _ = tx.send(if currently_visible {
                WindowAction::HideWidget
            } else {
                WindowAction::ShowWidget
            });
        }
    }

    pub fn save_widget_anchor(&self, center_x: i32, top_y: i32) {
        let mut s = self.inner.state.lock();
        if s.config.widget_position != Some((center_x, top_y)) {
            s.config.widget_position = Some((center_x, top_y));
            let _ = s.config.save();
        }
    }

    pub fn reset_widget_position(&self) {
        {
            let mut s = self.inner.state.lock();
            s.config.widget_position = None;
            let _ = s.config.save();
            s.version += 1;
        }
        if let Some(tx) = self.inner.window_action_tx.lock().as_ref() {
            let _ = tx.send(WindowAction::ResetWidgetPosition);
        }
        self.inner.toast("Widget reset to top-center", false);
    }

    pub fn quit(&self) {
        self.cancel_recording();
        self.inner.audio_player.stop();
        if let Some(cancel) = self.inner.download_cancel.lock().take() {
            cancel.store(true, Ordering::SeqCst);
        }
        if let Some(mut p) = self.inner.platform.lock().take() {
            p.shutdown();
        }
        if let Some(tx) = self.inner.window_action_tx.lock().as_ref() {
            let _ = tx.send(WindowAction::Quit);
        }
    }

    pub fn handle_platform_event(&self, ev: PlatformEvent) {
        match ev {
            PlatformEvent::HotkeyRecordPressed => {
                let mode = self.inner.state.lock().config.recording_mode;
                match mode {
                    RecordingMode::PushToTalk => {
                        if !self.inner.ptt_active.swap(true, Ordering::SeqCst) {
                            if !self.inner.state.lock().recording.is_busy() {
                                self.start_recording();
                            } else {
                                self.inner.ignore_next_release.store(true, Ordering::SeqCst);
                            }
                        }
                    }
                    RecordingMode::Toggle => {
                        self.toggle_recording();
                    }
                }
            }
            PlatformEvent::HotkeyRecordReleased => {
                let mode = self.inner.state.lock().config.recording_mode;
                if mode == RecordingMode::PushToTalk {
                    self.inner.ptt_active.store(false, Ordering::SeqCst);
                    if self.inner.ignore_next_release.swap(false, Ordering::SeqCst) {
                        return;
                    }
                    if self.inner.state.lock().recording.is_recording() {
                        self.stop_recording("push_to_talk");
                    }
                }
            }
            PlatformEvent::HotkeyCancelPressed => {
                if self.inner.state.lock().recording.is_recording() {
                    self.cancel_recording();
                }
            }
            PlatformEvent::HotkeyCopyLastPressed | PlatformEvent::TrayCopyLast => {
                self.copy_last_transcription();
            }
            PlatformEvent::TrayOpenMain => {
                self.show_main_window();
            }
            PlatformEvent::TrayToggleRecord => {
                self.toggle_recording();
            }
            PlatformEvent::TrayCancelRecord => {
                self.cancel_recording();
            }
            PlatformEvent::TrayToggleWidget => {
                self.toggle_widget_visibility();
            }
            PlatformEvent::TrayQuit => {
                self.quit();
            }
            PlatformEvent::HotkeyError(msg) => {
                self.inner.update(|s| s.hotkey_warning = Some(msg.clone()));
                self.inner.toast(msg, true);
            }
        }
    }

    pub fn toggle_recording(&self) {
        let is_rec = self.inner.state.lock().recording.is_recording();
        if is_rec {
            self.stop_recording("manual");
        } else {
            self.start_recording();
        }
    }

    pub fn start_recording(&self) {
        let (cfg, model_opt) = {
            let s = self.inner.state.lock();
            if s.recording.is_busy() {
                return;
            }
            let m = self.inner.models.lock().clone();
            (s.config.clone(), m)
        };

        let Some(models) = model_opt else {
            let status = model_manager::inspect_model_dir(&cfg.model_dir);
            if status.is_ready() {
                self.inner
                    .toast("Loading TinyASR model — please try again in a moment.", false);
                self.load_model_in_background();
            } else {
                self.inner.toast(
                    "TinyASR model is not downloaded yet. Open Settings → Storage & Model.",
                    true,
                );
            }
            return;
        };

        // Capture the user's active window before we begin recording so Stop from widget
        // can restore focus and insert text directly where they were typing.
        let target_hwnd = text_output::capture_foreground_hwnd();
        let (asr_tx, asr_rx) = std::sync::mpsc::channel::<AsrCommand>();

        let recording = match ActiveRecording::start(
            cfg.selected_microphone.as_deref(),
            &cfg.temp_dir(),
            asr_tx.clone(),
        ) {
            Ok(rec) => rec,
            Err(e) => {
                error!("Failed to start recording: {e}");
                self.inner.toast(format!("Microphone error: {e}"), true);
                return;
            }
        };

        // Stop any active playback so it doesn't bleed into the mic.
        self.inner.audio_player.stop();

        *self.inner.active_session.lock() = Some(ActiveSessionHandle {
            asr_tx,
            recording,
            target_hwnd,
            live_typed_text: String::new(),
            last_committed_len: 0,
        });

        let initial_lang = match cfg.language_mode {
            LanguageMode::Persian => "fa",
            LanguageMode::English => "en",
            LanguageMode::Auto => "fa",
        }
        .to_string();

        self.inner.update(|s| {
            s.recording = RecordingState::Recording {
                elapsed_secs: 0.0,
                level: 0.0,
                silence_secs: 0.0,
                silence_timeout_secs: cfg.silence_timeout_secs,
                auto_stop_on_silence: cfg.auto_stop_on_silence,
                committed: String::new(),
                open: String::new(),
                tail: String::new(),
                detected_lang: initial_lang,
            };
        });

        if let Some(p) = self.inner.platform.lock().as_ref() {
            p.set_escape_active(true);
        }
        self.inner.sync_tray();

        let inner = self.inner.clone();
        let lang_mode = cfg.language_mode;
        let beam_size = cfg.beam_size;
        let low_cpu = cfg.low_cpu_mode;
        let auto_stop = cfg.auto_stop_on_silence;
        let timeout_secs = cfg.silence_timeout_secs;

        thread::Builder::new()
            .name("voiceflow-asr".to_string())
            .spawn(move || {
                let start_instant = Instant::now();
                run_live_session(
                    models,
                    lang_mode,
                    beam_size,
                    low_cpu,
                    auto_stop,
                    timeout_secs,
                    asr_rx,
                    |update| match update {
                        AsrUpdate::Live {
                            committed,
                            open,
                            tail,
                            language,
                            elapsed_secs,
                            silence_secs,
                            level,
                        } => {
                            // Live-type directly into the user's active PC window as they speak.
                            let live_cfg = {
                                let s = inner.state.lock();
                                (
                                    s.config.auto_insert_text,
                                    s.config.live_insert_while_speaking,
                                )
                            };
                            if live_cfg.0 && live_cfg.1 && !committed.is_empty() {
                                // Append-only live typing: ONLY type TinyASR's finalized `committed`
                                // words into the active PC app. Never type unstable `open`/`tail`,
                                // and never backspace/delete/rewrite existing text!
                                let mut session_guard = inner.active_session.lock();
                                if let Some(handle) = session_guard.as_mut()
                                    && committed.len() > handle.last_committed_len
                                    && let Some(delta) = text_output::compute_append_delta(
                                        &handle.live_typed_text,
                                        &committed,
                                    )
                                {
                                    if let Err(e) = text_output::append_text(&delta) {
                                        warn!("Live append failed: {e}");
                                    } else {
                                        handle.live_typed_text.push_str(&delta);
                                        handle.last_committed_len = committed.len();
                                    }
                                }
                            }

                            inner.update(|s| {
                                if matches!(s.recording, RecordingState::Recording { .. }) {
                                    s.recording = RecordingState::Recording {
                                        elapsed_secs,
                                        level,
                                        silence_secs,
                                        silence_timeout_secs: timeout_secs,
                                        auto_stop_on_silence: auto_stop,
                                        committed,
                                        open,
                                        tail,
                                        detected_lang: language,
                                    };
                                }
                            });
                        }
                        AsrUpdate::SilenceTimeout => {
                            if let Some(handle) = inner.active_session.lock().as_ref() {
                                handle.recording.stop_stream();
                            }
                            inner.update(|s| s.recording = RecordingState::Finalizing);
                            if let Some(p) = inner.platform.lock().as_ref() {
                                p.set_escape_active(false);
                            }
                            inner.sync_tray();
                        }
                        AsrUpdate::Finished {
                            text,
                            language,
                            duration_secs,
                            stop_reason,
                        } => {
                            let elapsed_fallback = start_instant.elapsed().as_secs_f32();
                            inner.handle_session_finished(
                                text,
                                language,
                                duration_secs.max(elapsed_fallback.min(duration_secs + 0.5)),
                                stop_reason,
                            );
                        }
                        AsrUpdate::Cancelled => {
                            inner.handle_session_cancelled();
                        }
                    },
                );
            })
            .ok();
    }

    pub fn stop_recording(&self, stop_reason: &str) {
        let guard = self.inner.active_session.lock();
        let Some(handle) = guard.as_ref() else {
            return;
        };
        handle.recording.stop_stream();
        let _ = handle.asr_tx.send(AsrCommand::Finish {
            stop_reason: stop_reason.to_string(),
        });
        drop(guard);

        self.inner.update(|s| s.recording = RecordingState::Finalizing);
        if let Some(p) = self.inner.platform.lock().as_ref() {
            p.set_escape_active(false);
        }
        self.inner.sync_tray();
    }

    pub fn cancel_recording(&self) {
        let guard = self.inner.active_session.lock();
        if let Some(handle) = guard.as_ref() {
            handle.recording.stop_stream();
            let _ = handle.asr_tx.send(AsrCommand::Cancel);
            drop(guard);
        } else {
            drop(guard);
            self.inner.update(|s| s.recording = RecordingState::Idle);
        }
        if let Some(p) = self.inner.platform.lock().as_ref() {
            p.set_escape_active(false);
        }
        self.inner.sync_tray();
    }

    pub fn copy_text(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        match text_output::copy_to_clipboard(text) {
            Ok(()) => self.inner.toast("Copied to clipboard", false),
            Err(e) => self.inner.toast(format!("Clipboard error: {e}"), true),
        }
    }

    pub fn copy_last_transcription(&self) {
        let latest = self
            .inner
            .state
            .lock()
            .latest_entry
            .as_ref()
            .map(|e| e.text.clone());
        match latest {
            Some(text) if !text.trim().is_empty() => self.copy_text(&text),
            _ => self.inner.toast("No transcription available to copy yet", false),
        }
    }

    pub fn toggle_play_entry(&self, entry_id: i64) {
        let path_opt = self
            .inner
            .state
            .lock()
            .history
            .iter()
            .find(|e| e.id == entry_id)
            .map(|e| e.audio_path.clone());
        let Some(path) = path_opt else {
            return;
        };
        if !path.is_file() {
            self.inner.toast("Audio file was moved or deleted", true);
            return;
        }

        let inner = self.inner.clone();
        if let Err(e) = self.inner.audio_player.toggle_play(entry_id, path, move || {
            let pid = inner.audio_player.playing_entry_id();
            inner.update(|s| s.playing_entry_id = pid);
        }) {
            self.inner.toast(format!("Playback failed: {e}"), true);
        }
    }

    pub fn export_entry_audio(&self, entry_id: i64) {
        let entry_opt = self
            .inner
            .state
            .lock()
            .history
            .iter()
            .find(|e| e.id == entry_id)
            .cloned();
        let Some(entry) = entry_opt else {
            return;
        };
        let default_name = entry
            .audio_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("voiceflow_recording.wav")
            .to_string();

        let inner = self.inner.clone();
        thread::spawn(move || {
            if let Some(dest) = save_wav_dialog(&default_name) {
                match export_audio_file(&entry, &dest) {
                    Ok(()) => inner.toast(format!("Exported to {}", dest.display()), false),
                    Err(e) => inner.toast(format!("Export failed: {e}"), true),
                }
            }
        });
    }

    pub fn reveal_entry_audio(&self, entry_id: i64) {
        let path_opt = self
            .inner
            .state
            .lock()
            .history
            .iter()
            .find(|e| e.id == entry_id)
            .map(|e| e.audio_path.clone());
        if let Some(path) = path_opt {
            reveal_file_in_explorer(&path);
        }
    }

    pub fn delete_entry(&self, entry_id: i64) {
        if self.inner.audio_player.playing_entry_id() == Some(entry_id) {
            self.inner.audio_player.stop();
        }
        if let Err(e) = self.inner.db.lock().delete(entry_id) {
            self.inner.toast(format!("Failed to delete entry: {e}"), true);
            return;
        }
        self.inner.reload_history();
        self.inner.toast("Recording deleted", false);
    }

    pub fn clear_history(&self) {
        self.inner.audio_player.stop();
        if let Err(e) = self.inner.db.lock().clear_all() {
            self.inner.toast(format!("Failed to clear history: {e}"), true);
            return;
        }
        self.inner.reload_history();
        self.inner.toast("History cleared", false);
    }

    pub fn refresh_microphones(&self) {
        let mics = list_input_devices();
        self.inner.update(|s| s.microphones = mics);
    }

    pub fn update_config<F: FnOnce(&mut Config)>(&self, f: F) {
        let (record_hk, copy_hk, esc, hotkeys_changed, startup_changed, startup_val) = {
            let mut s = self.inner.state.lock();
            let old_rec = s.config.record_hotkey.clone();
            let old_copy = s.config.copy_last_hotkey.clone();
            let old_esc = s.config.escape_to_cancel;
            let old_startup = s.config.launch_at_startup;
            f(&mut s.config);
            s.config.silence_timeout_secs = s.config.silence_timeout_secs.clamp(3, 60);
            let _ = s.config.save();
            s.version += 1;
            let hk_changed = old_rec != s.config.record_hotkey
                || old_copy != s.config.copy_last_hotkey
                || old_esc != s.config.escape_to_cancel;
            let st_changed = old_startup != s.config.launch_at_startup;
            (
                s.config.record_hotkey.clone(),
                s.config.copy_last_hotkey.clone(),
                s.config.escape_to_cancel,
                hk_changed,
                st_changed,
                s.config.launch_at_startup,
            )
        };

        if hotkeys_changed {
            self.inner.update(|s| s.hotkey_warning = None);
            if let Some(p) = self.inner.platform.lock().as_ref() {
                p.update_hotkeys(&record_hk, &copy_hk, esc);
            }
        }
        if startup_changed {
            if let Err(e) = set_launch_at_startup(startup_val) {
                self.inner.toast(format!("Startup setting failed: {e}"), true);
            }
        }
    }

    pub fn set_language_mode(&self, mode: LanguageMode) {
        self.update_config(|c| c.language_mode = mode);
    }

    pub fn set_recording_mode(&self, mode: RecordingMode) {
        self.update_config(|c| c.recording_mode = mode);
    }

    pub fn set_insert_method(&self, method: InsertMethod) {
        self.update_config(|c| c.insert_method = method);
    }

    pub fn set_theme(&self, theme: AppTheme) {
        self.update_config(|c| c.theme = theme);
    }

    pub fn choose_model_dir(&self) {
        let inner = self.inner.clone();
        thread::spawn(move || {
            if let Some(dir) = pick_folder_dialog("Select TinyASR Model Download Folder") {
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    inner.toast(format!("Cannot access folder: {e}"), true);
                    return;
                }
                let status = model_manager::inspect_model_dir(&dir);
                let ready = status.is_ready();
                inner.update(|s| {
                    s.config.model_dir = dir.clone();
                    let _ = s.config.save();
                    s.model_status = status;
                });
                *inner.models.lock() = None;
                inner.toast(format!("Model location set to {}", dir.display()), false);
                if ready {
                    AppController { inner }.load_model_in_background();
                }
            }
        });
    }

    pub fn choose_data_dir(&self) {
        let inner = self.inner.clone();
        thread::spawn(move || {
            if let Some(dir) = pick_folder_dialog("Select VoiceFlow Recordings & Data Folder") {
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    inner.toast(format!("Cannot access folder: {e}"), true);
                    return;
                }
                let new_db_path = dir.join("voiceflow.db");
                match HistoryDb::open(&new_db_path) {
                    Ok(new_db) => {
                        inner.audio_player.stop();
                        *inner.db.lock() = new_db;
                        inner.update(|s| {
                            s.config.data_dir = dir.clone();
                            let _ = s.config.ensure_dirs();
                            let _ = s.config.save();
                        });
                        inner.reload_history();
                        inner.toast(format!("Data folder set to {}", dir.display()), false);
                    }
                    Err(e) => {
                        inner.toast(format!("Could not initialize data folder: {e}"), true);
                    }
                }
            }
        });
    }

    pub fn open_model_dir(&self) {
        let dir = self.inner.state.lock().config.model_dir.clone();
        open_folder_in_explorer(&dir);
    }

    pub fn open_data_dir(&self) {
        let dir = self.inner.state.lock().config.data_dir.clone();
        open_folder_in_explorer(&dir);
    }

    pub fn recheck_model_dir(&self) {
        let dir = self.inner.state.lock().config.model_dir.clone();
        let status = model_manager::inspect_model_dir(&dir);
        let ready = status.is_ready();
        self.inner.update(|s| s.model_status = status);
        if ready {
            self.load_model_in_background();
        }
    }

    pub fn start_model_download(&self) {
        if self.inner.state.lock().model_status.is_busy() {
            return;
        }
        let model_dir: PathBuf = self.inner.state.lock().config.model_dir.clone();
        let threads = self.inner.state.lock().config.asr_threads;
        let cancel = Arc::new(AtomicBool::new(false));
        *self.inner.download_cancel.lock() = Some(cancel.clone());

        let inner = self.inner.clone();
        thread::Builder::new()
            .name("voiceflow-model-dl".to_string())
            .spawn(move || {
                let res = model_manager::ensure_models_present(&model_dir, &cancel, |st| {
                    inner.update(|s| s.model_status = st);
                });
                *inner.download_cancel.lock() = None;
                match res {
                    Ok((_asr, _vad)) => {
                        inner.update(|s| s.model_status = ModelStatus::Loading);
                        match model_manager::load_models(&model_dir, threads) {
                            Ok(m) => {
                                *inner.models.lock() = Some(m);
                                let ready_status = model_manager::inspect_model_dir(&model_dir);
                                inner.update(|s| s.model_status = ready_status);
                                inner.toast("TinyASR model downloaded and ready!", false);
                            }
                            Err(e) => {
                                inner.update(|s| s.model_status = ModelStatus::Error(e.to_string()));
                                inner.toast(format!("Failed to load model: {e}"), true);
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        if msg.contains("cancelled") {
                            let st = model_manager::inspect_model_dir(&model_dir);
                            inner.update(|s| s.model_status = st);
                            inner.toast("Model download cancelled", false);
                        } else {
                            inner.update(|s| s.model_status = ModelStatus::Error(msg.clone()));
                            inner.toast(format!("Download failed: {msg}"), true);
                        }
                    }
                }
            })
            .ok();
    }

    pub fn cancel_model_download(&self) {
        if let Some(cancel) = self.inner.download_cancel.lock().take() {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn load_model_in_background(&self) {
        let model_dir = self.inner.state.lock().config.model_dir.clone();
        let threads = self.inner.state.lock().config.asr_threads;
        self.inner.update(|s| s.model_status = ModelStatus::Loading);
        let inner = self.inner.clone();
        thread::Builder::new()
            .name("voiceflow-model-load".to_string())
            .spawn(move || match model_manager::load_models(&model_dir, threads) {
                Ok(m) => {
                    *inner.models.lock() = Some(m);
                    let st = model_manager::inspect_model_dir(&model_dir);
                    inner.update(|s| s.model_status = st);
                }
                Err(e) => {
                    error!("Model load failed: {e}");
                    inner.update(|s| s.model_status = ModelStatus::Error(e.to_string()));
                }
            })
            .ok();
    }
}

impl Inner {
    fn update<F: FnOnce(&mut UiSnapshot)>(&self, f: F) {
        let mut s = self.state.lock();
        f(&mut s);
        s.version += 1;
    }

    fn reload_history(&self) {
        let history = self.db.lock().list(200).unwrap_or_default();
        let latest = history.first().cloned();
        self.update(|s| {
            s.history = history;
            s.latest_entry = latest;
        });
    }

    fn sync_tray(&self) {
        let (rec, widget_vis, tip) = {
            let s = self.state.lock();
            let tip = match &s.recording {
                RecordingState::Idle => "VoiceFlow — Ready",
                RecordingState::Recording { .. } => "VoiceFlow — Recording…",
                RecordingState::Finalizing => "VoiceFlow — Finalizing transcription…",
            };
            (s.recording.is_recording(), s.widget_visible, tip)
        };
        if let Some(p) = self.platform.lock().as_ref() {
            p.set_tray_state(rec, widget_vis, tip);
        }
    }

    fn toast(&self, message: impl Into<String>, is_error: bool) {
        let msg = message.into();
        let seq = {
            let mut sq = self.toast_seq.lock();
            *sq += 1;
            *sq
        };
        self.update(|s| s.toast = Some((msg, is_error)));

        let weak_state = Arc::downgrade(&self.state);
        let weak_seq = Arc::downgrade(&self.toast_seq);
        thread::spawn(move || {
            thread::sleep(std::time::Duration::from_secs(4));
            if let (Some(state_arc), Some(seq_arc)) = (weak_state.upgrade(), weak_seq.upgrade())
                && *seq_arc.lock() == seq
            {
                let mut s = state_arc.lock();
                s.toast = None;
                s.version += 1;
            }
        });
    }

    fn handle_session_finished(
        &self,
        text: String,
        language: String,
        duration_secs: f32,
        stop_reason: String,
    ) {
        let handle = self.active_session.lock().take();
        let cfg = self.state.lock().config.clone();

        let (audio_path, actual_duration, target_hwnd, already_typed) = match handle {
            Some(h) => {
                let target = h.target_hwnd;
                let typed = h.live_typed_text;
                match h.recording.finalize(&cfg.recordings_dir()) {
                    Ok((p, d)) => (Some(p), d.max(duration_secs), target, typed),
                    Err(e) => {
                        error!("Failed to save recording audio: {e}");
                        (None, duration_secs, target, typed)
                    }
                }
            }
            None => (None, duration_secs, 0, String::new()),
        };

        let clean_text = text.trim().to_string();
        if let Some(path) = audio_path {
            if !clean_text.is_empty() {
                if let Err(e) =
                    self.db
                        .lock()
                        .insert(&clean_text, &language, actual_duration, &path, &stop_reason)
                {
                    error!("Failed to save transcription to SQLite: {e}");
                }
                self.reload_history();
            } else {
                // Save audio only if the recording captured meaningful length; otherwise tidy up.
                if actual_duration >= 1.0 {
                    let _ = self.db.lock().insert(
                        "(No speech detected)",
                        &language,
                        actual_duration,
                        &path,
                        &stop_reason,
                    );
                    self.reload_history();
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }

        self.update(|s| s.recording = RecordingState::Idle);
        if let Some(p) = self.platform.lock().as_ref() {
            p.set_escape_active(false);
        }
        self.sync_tray();

        if clean_text.is_empty() {
            self.toast("No speech detected", false);
            return;
        }

        let output_text = if cfg.append_trailing_space {
            format!("{clean_text} ")
        } else {
            clean_text.clone()
        };

        if cfg.auto_copy_clipboard {
            if let Err(e) = text_output::copy_to_clipboard(&clean_text) {
                warn!("Auto-copy failed: {e}");
            }
        }

        if cfg.auto_insert_text {
            let insert_result = if !already_typed.is_empty() {
                // Append-only finish: NEVER backspace/delete already-typed sentences.
                match text_output::compute_append_delta(&already_typed, &output_text) {
                    Some(delta) => text_output::append_text(&delta),
                    None => Ok(()),
                }
            } else {
                text_output::insert_text(
                    &output_text,
                    target_hwnd,
                    cfg.insert_method,
                    cfg.restore_clipboard_after_paste,
                    cfg.auto_copy_clipboard,
                )
            };
            if let Err(e) = insert_result {
                warn!("Text insertion failed: {e}");
                self.toast("Copied to clipboard (could not type into target app)", false);
            } else {
                let reason_note = if stop_reason == "silence_timeout" {
                    " (stopped after silence)"
                } else {
                    ""
                };
                self.toast(format!("Transcribed & inserted{reason_note}"), false);
            }
        } else if cfg.auto_copy_clipboard {
            self.toast("Transcribed & copied to clipboard", false);
        } else {
            self.toast("Transcription complete", false);
        }

        info!(
            "Completed dictation: lang={language}, dur={actual_duration:.2}s, reason={stop_reason}"
        );
    }

    fn handle_session_cancelled(&self) {
        if let Some(handle) = self.active_session.lock().take() {
            // Stop immediately and delete temp audio; never insert remaining words or copy.
            handle.recording.cancel();
        }
        self.update(|s| s.recording = RecordingState::Idle);
        if let Some(p) = self.platform.lock().as_ref() {
            p.set_escape_active(false);
        }
        self.sync_tray();
        self.toast("Recording cancelled — nothing saved or inserted", false);
    }
}

/// Applies Win32 show/hide cleanly to a window handle captured from GPUI.
pub fn apply_window_visibility(hwnd: isize, visible: bool, activate: bool) {
    set_window_visible(hwnd, visible, activate);
}
