use crate::config::{
    AppTheme, InsertMethod, LanguageMode, RecordingMode, contains_rtl, format_bytes,
    format_duration,
};
use crate::controller::{AppController, RecordingState, UiSnapshot};
use crate::history::HistoryEntry;
use crate::model_manager::ModelStatus;
use crate::ui::theme::Theme;
use gpui::{
    Context, FontWeight, SharedString, Window, div, prelude::*, px, relative,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Home,
    History,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryFilter {
    All,
    Persian,
    English,
}

pub struct MainWindowView {
    controller: Arc<AppController>,
    last_version: u64,
    active_tab: ActiveTab,
    history_filter: HistoryFilter,
    confirm_clear_history: bool,
    last_preview: String,
    shown_chars: usize,
    char_accum: f32,
    word_prefix: String,
    word_fresh: String,
    word_anim_t: f32,
    cursor_phase: f32,
    last_frame_at: Instant,
    pub hwnd: isize,
}

impl MainWindowView {
    pub fn new(controller: Arc<AppController>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let last_version = controller.version();
        let hwnd = extract_win32_hwnd(window);

        let ctrl = controller.clone();
        cx.spawn(async move |this, cx| {
            let mut seen = last_version;
            loop {
                let active_anim = this
                    .read_with(cx, |v, _| {
                        v.shown_chars < v.last_preview.chars().count()
                            || v.word_anim_t < 1.0
                            || ctrl.snapshot().recording.is_recording()
                    })
                    .unwrap_or(false);
                cx.background_executor()
                    .timer(Duration::from_millis(if active_anim { 16 } else { 110 }))
                    .await;
                let ver = ctrl.version();
                let preview = ctrl.snapshot().recording.live_preview();
                let is_rec = ctrl.snapshot().recording.is_recording();
                let ok = this.update(cx, |view, cx| {
                    let now = Instant::now();
                    let dt = now
                        .duration_since(view.last_frame_at)
                        .as_secs_f32()
                        .clamp(0.001, 0.05);
                    view.last_frame_at = now;

                    let mut dirty = ver != seen;
                    if dirty {
                        seen = ver;
                        view.last_version = ver;
                    }
                    if preview != view.last_preview {
                        let common = view
                            .last_preview
                            .chars()
                            .zip(preview.chars())
                            .take_while(|(a, b)| a == b)
                            .count();
                        view.shown_chars = view.shown_chars.min(common);
                        view.last_preview = preview;
                        if view.last_preview.is_empty() {
                            view.shown_chars = 0;
                            view.char_accum = 0.0;
                            view.word_prefix.clear();
                            view.word_fresh.clear();
                            view.word_anim_t = 1.0;
                        }
                        dirty = true;
                    }
                    let target_len = view.last_preview.chars().count();
                    if view.shown_chars < target_len {
                        let backlog = (target_len - view.shown_chars) as f32;
                        let chars_per_sec = (42.0 + backlog * 3.0).clamp(42.0, 150.0);
                        view.char_accum += chars_per_sec * dt;
                        let step = view.char_accum.floor() as usize;
                        if step > 0 {
                            view.char_accum -= step as f32;
                            view.shown_chars = (view.shown_chars + step).min(target_len);
                            let vis: String =
                                view.last_preview.chars().take(view.shown_chars).collect();
                            let (p, f) = split_last_word_home(&vis);
                            if f != view.word_fresh {
                                view.word_anim_t = 0.0;
                            }
                            view.word_prefix = p;
                            view.word_fresh = f;
                            dirty = true;
                        }
                    }
                    if view.word_anim_t < 1.0 {
                        view.word_anim_t = (view.word_anim_t + dt / 0.45).min(1.0);
                        dirty = true;
                    }
                    if is_rec {
                        view.cursor_phase =
                            (view.cursor_phase + dt * 6.5) % (std::f32::consts::TAU * 100.0);
                        dirty = true;
                    }
                    if dirty {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            controller,
            last_version,
            active_tab: ActiveTab::Home,
            history_filter: HistoryFilter::All,
            confirm_clear_history: false,
            last_preview: String::new(),
            shown_chars: 0,
            char_accum: 0.0,
            word_prefix: String::new(),
            word_fresh: String::new(),
            word_anim_t: 1.0,
            cursor_phase: 0.0,
            last_frame_at: Instant::now(),
            hwnd,
        }
    }

    fn render_sidebar(
        &self,
        snap: &UiSnapshot,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let history_count = snap.history.len();
        let is_ready = snap.model_status.is_ready();
        let is_busy = snap.model_status.is_busy();
        let is_rec = snap.recording.is_recording();

        let status_dot = if is_rec {
            t.danger
        } else if is_ready {
            t.success
        } else if is_busy {
            t.accent
        } else {
            t.warning
        };

        let status_label = if is_rec {
            "Recording active"
        } else if is_ready {
            "Offline · Ready"
        } else if is_busy {
            "Setting up model…"
        } else {
            "Model missing"
        };

        let ctrl_widget = self.controller.clone();
        let ctrl_theme = self.controller.clone();
        let next_theme = if snap.config.theme == AppTheme::Dark {
            AppTheme::Light
        } else {
            AppTheme::Dark
        };

        div()
            .w(px(212.0))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .justify_between()
            .bg(t.bg_sidebar)
            .border_r_1()
            .border_color(t.border)
            .p(px(14.0))
            // Top: Brand + Navigation
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(20.0))
                    // Brand header
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .px(px(4.0))
                            .child(
                                div()
                                    .size(px(34.0))
                                    .rounded(px(10.0))
                                    .bg(t.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(t.accent_text)
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .child("VF"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(t.text_primary)
                                            .child("VoiceFlow"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(t.text_muted)
                                            .child("Offline EN / FA Dictation"),
                                    ),
                            ),
                    )
                    // Navigation items
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(self.nav_item("Home", ActiveTab::Home, None, t, cx))
                            .child(self.nav_item(
                                "History",
                                ActiveTab::History,
                                if history_count > 0 {
                                    Some(history_count.to_string())
                                } else {
                                    None
                                },
                                t,
                                cx,
                            ))
                            .child(self.nav_item("Settings", ActiveTab::Settings, None, t, cx)),
                    ),
            )
            // Bottom: Status card + quick toggles
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .p(px(10.0))
                            .rounded(px(10.0))
                            .bg(t.bg_surface)
                            .border_1()
                            .border_color(t.border)
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(div().size(px(8.0)).rounded_full().bg(status_dot))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text_primary)
                                            .child(status_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child(format!(
                                        "{} · {}",
                                        snap.config.recording_mode.label(),
                                        snap.config.record_hotkey
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("sidebar-widget-toggle")
                                    .flex_1()
                                    .h(px(30.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(8.0))
                                    .bg(t.bg_surface)
                                    .border_1()
                                    .border_color(t.border)
                                    .hover(|s| s.bg(t.bg_surface_hover))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(t.text_secondary)
                                    .child(if snap.widget_visible {
                                        "Hide Widget"
                                    } else {
                                        "Show Widget"
                                    })
                                    .on_click(move |_, _, _| {
                                        ctrl_widget.toggle_widget_visibility();
                                    }),
                            )
                            .child(
                                div()
                                    .id("sidebar-theme-toggle")
                                    .w(px(58.0))
                                    .h(px(30.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(8.0))
                                    .bg(t.bg_surface)
                                    .border_1()
                                    .border_color(t.border)
                                    .hover(|s| s.bg(t.bg_surface_hover))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(t.text_secondary)
                                    .child(if t.is_dark { "Light" } else { "Dark" })
                                    .on_click(move |_, _, _| {
                                        ctrl_theme.set_theme(next_theme);
                                    }),
                            ),
                    ),
            )
    }

    fn nav_item(
        &self,
        label: &'static str,
        tab: ActiveTab,
        badge: Option<String>,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.active_tab == tab;
        div()
            .id(SharedString::from(format!("nav-{label}")))
            .w_full()
            .h(px(36.0))
            .px(px(10.0))
            .rounded(px(9.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .bg(if active { t.accent_soft } else { t.bg_sidebar })
            .border_1()
            .border_color(if active {
                t.accent
            } else {
                gpui::transparent_black()
            })
            .hover(|s| {
                if active {
                    s
                } else {
                    s.bg(t.bg_surface_hover)
                }
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                view.active_tab = tab;
                view.confirm_clear_history = false;
                cx.notify();
            }))
            .child(
                div()
                    .text_sm()
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active { t.accent } else { t.text_secondary })
                    .child(label),
            )
            .when_some(badge, |el, b| {
                el.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(t.bg_surface)
                        .border_1()
                        .border_color(t.border)
                        .text_size(px(10.5))
                        .text_color(t.text_muted)
                        .child(b),
                )
            })
    }

    fn render_home(
        &self,
        snap: &UiSnapshot,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_rec = snap.recording.is_recording();
        let is_finalizing = matches!(snap.recording, RecordingState::Finalizing);
        let silence_rem = snap.recording.silence_warning_remaining();
        let preview = snap.recording.live_preview();
        let preview_rtl = contains_rtl(&preview);

        let (elapsed_secs, level, detected_lang, silence_secs, timeout_secs) =
            match &snap.recording {
                RecordingState::Recording {
                    elapsed_secs,
                    level,
                    detected_lang,
                    silence_secs,
                    silence_timeout_secs,
                    ..
                } => (
                    *elapsed_secs,
                    *level,
                    detected_lang.to_uppercase(),
                    *silence_secs,
                    *silence_timeout_secs,
                ),
                _ => (
                    0.0,
                    0.0,
                    match snap.config.language_mode {
                        LanguageMode::Auto => "EN / FA".to_string(),
                        LanguageMode::Persian => "FA".to_string(),
                        LanguageMode::English => "EN".to_string(),
                    },
                    0.0,
                    snap.config.silence_timeout_secs,
                ),
            };

        let ctrl_toggle = self.controller.clone();
        let ctrl_cancel = self.controller.clone();
        let ctrl_dl = self.controller.clone();

        div()
            .id("home-scroll")
            .size_full()
            .overflow_y_scroll()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(18.0))
            // Header row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_primary)
                                    .child("Dictation"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child("Fast offline Persian & English speech-to-text powered by TinyASR"),
                            ),
                    )
                    // Language selector pills
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.0))
                            .p(px(3.0))
                            .rounded(px(9.0))
                            .bg(t.bg_surface)
                            .border_1()
                            .border_color(t.border)
                            .child(self.lang_pill("Auto", LanguageMode::Auto, snap.config.language_mode, t))
                            .child(self.lang_pill("فارسی", LanguageMode::Persian, snap.config.language_mode, t))
                            .child(self.lang_pill("English", LanguageMode::English, snap.config.language_mode, t)),
                    ),
            )
            // First-run model missing / downloading banner
            .when(!snap.model_status.is_ready(), |el| {
                let is_busy = snap.model_status.is_busy();
                let frac = match &snap.model_status {
                    ModelStatus::Downloading { fraction, .. } => *fraction,
                    _ => 0.0,
                };
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .p(px(14.0))
                        .rounded(px(12.0))
                        .bg(if matches!(snap.model_status, ModelStatus::Error(_)) {
                            t.danger_soft
                        } else {
                            t.warning_soft
                        })
                        .border_1()
                        .border_color(if matches!(snap.model_status, ModelStatus::Error(_)) {
                            t.danger
                        } else {
                            t.warning
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(12.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(t.text_primary)
                                                .child(if is_busy {
                                                    "Preparing TinyASR Model"
                                                } else {
                                                    "Speech Model Required (en-fa.tzf)"
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(t.text_secondary)
                                                .child(format!(
                                                    "{} · Location: {}",
                                                    snap.model_status.summary(),
                                                    snap.config.model_dir.display()
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .id("home-model-settings-btn")
                                                .px(px(11.0))
                                                .h(px(32.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(8.0))
                                                .bg(t.bg_surface)
                                                .border_1()
                                                .border_color(t.border_strong)
                                                .hover(|s| s.bg(t.bg_surface_hover))
                                                .cursor_pointer()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(t.text_primary)
                                                .child("Choose Folder")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.active_tab = ActiveTab::Settings;
                                                    cx.notify();
                                                })),
                                        )
                                        .when(!is_busy, |b| {
                                            b.child(
                                                div()
                                                    .id("home-model-dl-btn")
                                                    .px(px(12.0))
                                                    .h(px(32.0))
                                                    .flex()
                                                    .items_center()
                                                    .rounded(px(8.0))
                                                    .bg(t.accent)
                                                    .hover(|s| s.bg(t.accent_hover))
                                                    .cursor_pointer()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(t.accent_text)
                                                    .child("Download Model")
                                                    .on_click(move |_, _, _| {
                                                        ctrl_dl.start_model_download();
                                                    }),
                                            )
                                        }),
                                ),
                        )
                        .when(matches!(snap.model_status, ModelStatus::Downloading { .. }), |b| {
                            b.child(
                                div()
                                    .w_full()
                                    .h(px(6.0))
                                    .rounded_full()
                                    .bg(t.bg_input)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(frac.clamp(0.02, 1.0)))
                                            .rounded_full()
                                            .bg(t.accent),
                                    ),
                            )
                        }),
                )
            })
            // Hotkey conflict warning banner
            .when_some(snap.hotkey_warning.clone(), |el, warn_msg| {
                el.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(9.0))
                        .bg(t.warning_soft)
                        .border_1()
                        .border_color(t.warning)
                        .text_xs()
                        .text_color(t.text_primary)
                        .child(warn_msg),
                )
            })
            // Main Recording Control Card
            .child(
                div()
                    .w_full()
                    .p(px(20.0))
                    .rounded(px(14.0))
                    .bg(t.bg_surface)
                    .border_1()
                    .border_color(if silence_rem.is_some() {
                        t.warning
                    } else if is_rec {
                        t.danger
                    } else {
                        t.border
                    })
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    // Status row + controls
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(16.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .size(px(10.0))
                                                    .rounded_full()
                                                    .bg(if silence_rem.is_some() {
                                                        t.warning
                                                    } else if is_rec {
                                                        t.danger
                                                    } else if is_finalizing {
                                                        t.accent
                                                    } else {
                                                        t.text_muted
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(t.text_primary)
                                                    .child(if is_finalizing {
                                                        "Finalizing Transcription…".to_string()
                                                    } else if is_rec {
                                                        format!("Recording · {}", format_duration(elapsed_secs))
                                                    } else {
                                                        "Ready to Record".to_string()
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .bg(t.accent_soft)
                                                    .text_color(t.accent)
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::BOLD)
                                                    .child(detected_lang),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(t.text_muted)
                                            .child(format!(
                                                "{} · Hotkey: {} · Auto-stop after {}s silence",
                                                snap.config.recording_mode.label(),
                                                snap.config.record_hotkey,
                                                snap.config.silence_timeout_secs
                                            )),
                                    ),
                            )
                            // Buttons
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .when(is_rec, |el| {
                                        el.child(
                                            div()
                                                .id("home-cancel-btn")
                                                .h(px(38.0))
                                                .px(px(14.0))
                                                .rounded(px(9.0))
                                                .bg(t.bg_surface_hover)
                                                .border_1()
                                                .border_color(t.border_strong)
                                                .hover(|s| s.border_color(t.danger))
                                                .flex()
                                                .items_center()
                                                .cursor_pointer()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(t.text_primary)
                                                .child("Cancel (Esc)")
                                                .on_click(move |_, _, _| {
                                                    ctrl_cancel.cancel_recording();
                                                }),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("home-record-btn")
                                            .h(px(38.0))
                                            .px(px(18.0))
                                            .rounded(px(9.0))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .cursor_pointer()
                                            .bg(if is_rec { t.danger } else { t.accent })
                                            .hover(|s| {
                                                s.bg(if is_rec {
                                                    t.danger_hover
                                                } else {
                                                    t.accent_hover
                                                })
                                            })
                                            .text_color(if is_rec {
                                                gpui::white()
                                            } else {
                                                t.accent_text
                                            })
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(if is_rec {
                                                "■  Stop Recording"
                                            } else if is_finalizing {
                                                "Finalizing…"
                                            } else {
                                                "●  Start Recording"
                                            })
                                            .on_click(move |_, _, _| {
                                                if !is_finalizing {
                                                    ctrl_toggle.toggle_recording();
                                                }
                                            }),
                                    ),
                            ),
                    )
                    // Audio level bar
                    .when(is_rec, |el| {
                        el.child(
                            div()
                                .w_full()
                                .h(px(6.0))
                                .rounded_full()
                                .bg(t.bg_input)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(level.clamp(0.02, 1.0)))
                                        .rounded_full()
                                        .bg(if silence_rem.is_some() {
                                            t.warning
                                        } else {
                                            t.accent
                                        }),
                                ),
                        )
                    })
                    // Clear silence warning indicator when approaching timeout
                    .when_some(silence_rem, |el, rem| {
                        let ratio = (silence_secs / timeout_secs.max(1) as f32).clamp(0.0, 1.0);
                        el.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .p(px(10.0))
                                .rounded(px(9.0))
                                .bg(t.warning_soft)
                                .border_1()
                                .border_color(t.warning)
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(t.warning)
                                                .child(format!(
                                                    "No speech detected — stopping automatically in {}s",
                                                    rem.ceil() as u32
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(t.text_secondary)
                                                .child("Speak to continue or click Stop"),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.0))
                                        .rounded_full()
                                        .bg(t.bg_input)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(ratio))
                                                .rounded_full()
                                                .bg(t.warning),
                                        ),
                                ),
                        )
                    })
                    // Live Transcription Preview
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.text_muted)
                                            .child("LIVE TRANSCRIPTION PREVIEW"),
                                    )
                                    .when(!preview.is_empty(), |el| {
                                        let c_copy = self.controller.clone();
                                        let txt = preview.clone();
                                        el.child(small_action_btn(
                                            "home-copy-live",
                                            "Copy Live",
                                            t,
                                            false,
                                            move || c_copy.copy_text(&txt),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_h(px(92.0))
                                    .p(px(14.0))
                                    .rounded(px(10.0))
                                    .bg(t.bg_input)
                                    .border_1()
                                    .border_color(t.border)
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .when(preview_rtl, |el| el.justify_end())
                                    .child(if !preview.is_empty() {
                                        let word_ease = 1.0 - (1.0 - self.word_anim_t.clamp(0.0, 1.0)).powi(3);
                                        let pulse = (self.cursor_phase.sin() * 0.5 + 0.5).clamp(0.0, 1.0);
                                        let mut cur_col = t.accent;
                                        cur_col.a = 0.25 + 0.75 * pulse;

                                        if preview_rtl {
                                            // Single coherent Persian string so RTL word order stays 100% accurate.
                                            let shown_rtl: String = self
                                                .last_preview
                                                .chars()
                                                .take(self.shown_chars.max(1))
                                                .collect();
                                            div()
                                                .w_full()
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .justify_end()
                                                .when(is_rec, |el| {
                                                    el.child(
                                                        div()
                                                            .mr(px(6.0))
                                                            .w(px(2.5))
                                                            .h(px(16.0))
                                                            .flex_shrink_0()
                                                            .rounded_full()
                                                            .bg(cur_col),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .line_height(px(23.0))
                                                        .text_color(t.text_primary)
                                                        .child(SharedString::from(shown_rtl)),
                                                )
                                                .into_any_element()
                                        } else {
                                            let mut fresh_col = t.text_primary;
                                            fresh_col.h = t.accent_hover.h + (t.text_primary.h - t.accent_hover.h) * word_ease;
                                            fresh_col.s = t.accent_hover.s + (t.text_primary.s - t.accent_hover.s) * word_ease;
                                            fresh_col.l = t.accent_hover.l + (t.text_primary.l - t.accent_hover.l) * word_ease;
                                            fresh_col.a = (0.3 + 0.7 * word_ease).clamp(0.0, 1.0);
                                            let mut glow_bg = t.accent_soft;
                                            glow_bg.a *= (1.0 - word_ease) * 0.9;

                                            div()
                                                .w_full()
                                                .flex()
                                                .flex_row()
                                                .flex_wrap()
                                                .items_center()
                                                .when(!self.word_prefix.is_empty(), |el| {
                                                    el.child(
                                                        div()
                                                            .text_sm()
                                                            .line_height(px(23.0))
                                                            .text_color(t.text_primary)
                                                            .child(SharedString::from(self.word_prefix.clone())),
                                                    )
                                                })
                                                .when(!self.word_fresh.is_empty(), |el| {
                                                    el.child(
                                                        div()
                                                            .px(px(if self.word_anim_t < 0.9 { 3.0 } else { 0.0 }))
                                                            .rounded(px(4.0))
                                                            .bg(glow_bg)
                                                            .text_sm()
                                                            .line_height(px(23.0))
                                                            .font_weight(if self.word_anim_t < 0.7 {
                                                                FontWeight::SEMIBOLD
                                                            } else {
                                                                FontWeight::NORMAL
                                                            })
                                                            .text_color(fresh_col)
                                                            .child(SharedString::from(self.word_fresh.clone())),
                                                    )
                                                })
                                                .when(is_rec, |el| {
                                                    el.child(
                                                        div()
                                                            .ml(px(5.0))
                                                            .w(px(2.5))
                                                            .h(px(16.0))
                                                            .rounded_full()
                                                            .bg(cur_col),
                                                    )
                                                })
                                                .into_any_element()
                                        }
                                    } else {
                                        div()
                                            .w_full()
                                            .text_sm()
                                            .line_height(px(23.0))
                                            .text_color(t.text_muted)
                                            .child(SharedString::from(if is_rec {
                                                "Listening… speak naturally in Persian or English."
                                                    .to_string()
                                            } else if is_finalizing {
                                                "Finishing decoding…".to_string()
                                            } else {
                                                "Live words appear here as you speak.".to_string()
                                            }))
                                            .into_any_element()
                                    }),
                            ),
                    ),
            )
            // Last Transcription Card
            .child(self.render_last_transcription_card(snap, t, cx))
    }

    fn render_last_transcription_card(
        &self,
        snap: &UiSnapshot,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let latest = snap.latest_entry.clone();
        div()
            .w_full()
            .p(px(18.0))
            .rounded(px(14.0))
            .bg(t.bg_surface)
            .border_1()
            .border_color(t.border)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .child("Last Transcription"),
                            )
                            .when_some(latest.as_ref(), |el, e| {
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(t.text_muted)
                                        .child(format!(
                                            "{} · {} · {}",
                                            e.formatted_timestamp(),
                                            format_duration(e.duration_secs),
                                            e.language.to_uppercase()
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("home-open-history-link")
                            .text_xs()
                            .text_color(t.accent)
                            .cursor_pointer()
                            .hover(|s| s.text_color(t.accent_hover))
                            .child("View all history →")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.active_tab = ActiveTab::History;
                                cx.notify();
                            })),
                    ),
            )
            .child(match latest {
                Some(entry) => {
                    let is_rtl = contains_rtl(&entry.text);
                    let is_playing = snap.playing_entry_id == Some(entry.id);
                    let c_copy = self.controller.clone();
                    let c_play = self.controller.clone();
                    let c_export = self.controller.clone();
                    let c_reveal = self.controller.clone();
                    let text_clone = entry.text.clone();
                    let id = entry.id;

                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w_full()
                                .p(px(12.0))
                                .rounded(px(9.0))
                                .bg(t.bg_input)
                                .border_1()
                                .border_color(t.border)
                                .flex()
                                .when(is_rtl, |el| el.justify_end())
                                .child(
                                    div()
                                        .text_sm()
                                        .line_height(px(22.0))
                                        .text_color(t.text_primary)
                                        .child(SharedString::from(entry.text)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(8.0))
                                .child(small_action_btn("last-copy", "Copy", t, false, move || {
                                    c_copy.copy_text(&text_clone);
                                }))
                                .child(small_action_btn(
                                    "last-play",
                                    if is_playing { "Stop Audio" } else { "Play Audio" },
                                    t,
                                    false,
                                    move || {
                                        c_play.toggle_play_entry(id);
                                    },
                                ))
                                .child(small_action_btn(
                                    "last-export",
                                    "Export WAV",
                                    t,
                                    false,
                                    move || {
                                        c_export.export_entry_audio(id);
                                    },
                                ))
                                .child(small_action_btn(
                                    "last-locate",
                                    "Locate File",
                                    t,
                                    false,
                                    move || {
                                        c_reveal.reveal_entry_audio(id);
                                    },
                                )),
                        )
                        .into_any_element()
                }
                None => div()
                    .py(px(18.0))
                    .text_xs()
                    .text_color(t.text_muted)
                    .child("No completed recordings yet. Press your hotkey or click Start Recording to dictate.")
                    .into_any_element(),
            })
    }

    fn lang_pill(
        &self,
        label: &'static str,
        mode: LanguageMode,
        current: LanguageMode,
        t: Theme,
    ) -> impl IntoElement {
        let active = mode == current;
        let ctrl = self.controller.clone();
        div()
            .id(SharedString::from(format!("lang-pill-{label}")))
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if active { t.accent } else { gpui::transparent_black() })
            .text_xs()
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if active {
                t.accent_text
            } else {
                t.text_secondary
            })
            .child(label)
            .on_click(move |_, _, _| {
                ctrl.set_language_mode(mode);
            })
    }

    fn render_history(
        &self,
        snap: &UiSnapshot,
        t: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let total_count = snap.history.len();
        let filtered: Vec<&HistoryEntry> = snap
            .history
            .iter()
            .filter(|e| match self.history_filter {
                HistoryFilter::All => true,
                HistoryFilter::Persian => e.language.eq_ignore_ascii_case("fa"),
                HistoryFilter::English => e.language.eq_ignore_ascii_case("en"),
            })
            .collect();
        let count = filtered.len();
        let ctrl_clear = self.controller.clone();

        div()
            .id("history-scroll")
            .size_full()
            .overflow_y_scroll()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            // Header
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.text_primary)
                                    .child(format!("History ({count})")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .truncate()
                                    .child(format!(
                                        "Stored locally at {}",
                                        snap.config.data_dir.display()
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .flex_shrink_0()
                            // Language filter pills
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(3.0))
                                    .p(px(3.0))
                                    .rounded(px(9.0))
                                    .bg(t.bg_surface)
                                    .border_1()
                                    .border_color(t.border)
                                    .children(
                                        [
                                            ("All", HistoryFilter::All),
                                            ("فارسی", HistoryFilter::Persian),
                                            ("English", HistoryFilter::English),
                                        ]
                                        .into_iter()
                                        .map(|(lbl, f)| {
                                            let active = self.history_filter == f;
                                            div()
                                                .id(SharedString::from(format!("hf-{lbl}")))
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .cursor_pointer()
                                                .bg(if active {
                                                    t.accent
                                                } else {
                                                    gpui::transparent_black()
                                                })
                                                .text_xs()
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(if active {
                                                    t.accent_text
                                                } else {
                                                    t.text_secondary
                                                })
                                                .child(lbl)
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    view.history_filter = f;
                                                    cx.notify();
                                                }))
                                        }),
                                    ),
                            )
                            .when(total_count > 0, |el| {
                                el.child(if self.confirm_clear_history {
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("hist-clear-confirm")
                                                .px(px(12.0))
                                                .h(px(32.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(8.0))
                                                .bg(t.danger)
                                                .hover(|s| s.bg(t.danger_hover))
                                                .cursor_pointer()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(gpui::white())
                                                .child("Confirm Delete All")
                                                .on_click(cx.listener(move |view, _, _, cx| {
                                                    ctrl_clear.clear_history();
                                                    view.confirm_clear_history = false;
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("hist-clear-cancel")
                                                .px(px(10.0))
                                                .h(px(32.0))
                                                .flex()
                                                .items_center()
                                                .rounded(px(8.0))
                                                .bg(t.bg_surface)
                                                .border_1()
                                                .border_color(t.border)
                                                .cursor_pointer()
                                                .text_xs()
                                                .text_color(t.text_secondary)
                                                .child("Cancel")
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.confirm_clear_history = false;
                                                    cx.notify();
                                                })),
                                        )
                                        .into_any_element()
                                } else {
                                    div()
                                        .id("hist-clear-btn")
                                        .px(px(12.0))
                                        .h(px(32.0))
                                        .flex()
                                        .items_center()
                                        .rounded(px(8.0))
                                        .bg(t.bg_surface)
                                        .border_1()
                                        .border_color(t.border)
                                        .hover(|s| s.border_color(t.danger))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(t.danger)
                                        .child("Clear History")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.confirm_clear_history = true;
                                            cx.notify();
                                        }))
                                        .into_any_element()
                                })
                            }),
                    ),
            )
            // Entries
            .child(if filtered.is_empty() {
                div()
                    .w_full()
                    .p(px(36.0))
                    .rounded(px(14.0))
                    .bg(t.bg_surface)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(if total_count == 0 {
                                "No recordings yet"
                            } else {
                                "No recordings match this language filter"
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_muted)
                            .child("Completed dictations and their WAV audio files will appear here."),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .children(
                        filtered
                            .into_iter()
                            .map(|entry| self.render_history_card(entry, snap.playing_entry_id, t)),
                    )
                    .into_any_element()
            })
    }

    fn render_history_card(
        &self,
        entry: &HistoryEntry,
        playing_id: Option<i64>,
        t: Theme,
    ) -> impl IntoElement {
        let id = entry.id;
        let is_playing = playing_id == Some(id);
        let is_rtl = contains_rtl(&entry.text);
        let text_for_copy = entry.text.clone();
        let file_name = entry
            .audio_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("recording.wav")
            .to_string();

        let c_copy = self.controller.clone();
        let c_play = self.controller.clone();
        let c_export = self.controller.clone();
        let c_reveal = self.controller.clone();
        let c_del = self.controller.clone();

        div()
            .w_full()
            .p(px(14.0))
            .rounded(px(12.0))
            .bg(t.bg_surface)
            .border_1()
            .border_color(if is_playing { t.accent } else { t.border })
            .flex()
            .flex_col()
            .gap(px(10.0))
            // Metadata row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_secondary)
                                    .child(entry.formatted_timestamp()),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(px(4.0))
                                    .bg(t.accent_soft)
                                    .text_color(t.accent)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(entry.language.to_uppercase()),
                            )
                            .when(entry.stop_reason == "silence_timeout", |el| {
                                el.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(t.warning_soft)
                                        .text_color(t.warning)
                                        .text_size(px(10.0))
                                        .child("Silence stop"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(format!(
                                "{} · {} · {}",
                                format_duration(entry.duration_secs),
                                format_bytes(entry.audio_size_bytes),
                                file_name
                            )),
                    ),
            )
            // Transcription text (RTL-aware)
            .child(
                div()
                    .w_full()
                    .flex()
                    .when(is_rtl, |el| el.justify_end())
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(21.0))
                            .text_color(t.text_primary)
                            .child(SharedString::from(entry.text.clone())),
                    ),
            )
            // Actions row
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(small_action_btn(
                                SharedString::from(format!("h-copy-{id}")),
                                "Copy",
                                t,
                                false,
                                move || c_copy.copy_text(&text_for_copy),
                            ))
                            .child(small_action_btn(
                                SharedString::from(format!("h-play-{id}")),
                                if is_playing { "Stop" } else { "Play" },
                                t,
                                false,
                                move || c_play.toggle_play_entry(id),
                            ))
                            .child(small_action_btn(
                                SharedString::from(format!("h-export-{id}")),
                                "Export WAV",
                                t,
                                false,
                                move || c_export.export_entry_audio(id),
                            ))
                            .child(small_action_btn(
                                SharedString::from(format!("h-locate-{id}")),
                                "Locate",
                                t,
                                false,
                                move || c_reveal.reveal_entry_audio(id),
                            )),
                    )
                    .child(small_action_btn(
                        SharedString::from(format!("h-del-{id}")),
                        "Delete",
                        t,
                        true,
                        move || c_del.delete_entry(id),
                    )),
            )
    }

    fn render_settings(&self, snap: &UiSnapshot, t: Theme) -> impl IntoElement {
        let cfg = &snap.config;

        let ctrl_pick_model = self.controller.clone();
        let ctrl_open_model = self.controller.clone();
        let ctrl_recheck_model = self.controller.clone();
        let ctrl_dl_model = self.controller.clone();
        let ctrl_cancel_dl = self.controller.clone();

        let ctrl_pick_data = self.controller.clone();
        let ctrl_open_data = self.controller.clone();

        let ctrl_refresh_mic = self.controller.clone();

        let is_model_ready = snap.model_status.is_ready();
        let is_model_busy = snap.model_status.is_busy();
        let dl_fraction = match &snap.model_status {
            ModelStatus::Downloading { fraction, .. } => *fraction,
            _ => 0.0,
        };

        div()
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            // Header
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(t.text_primary)
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .child("All preferences persist automatically in your chosen data directory."),
                    ),
            )
            // 1. Storage & Model Download (high-priority user requirement!)
            .child(
                settings_card("Storage & Model Management", t)
                    // Model folder
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .child("Model Download Location"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child("Choose any folder or drive for TinyASR (en-fa.tzf + silero_vad.onnx). Existing models are reused without re-downloading."),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(t.bg_input)
                                            .border_1()
                                            .border_color(t.border)
                                            .text_xs()
                                            .text_color(t.text_primary)
                                            .truncate()
                                            .child(cfg.model_dir.display().to_string()),
                                    )
                                    .child(small_action_btn(
                                        "set-pick-model",
                                        "Change Folder…",
                                        t,
                                        false,
                                        move || ctrl_pick_model.choose_model_dir(),
                                    ))
                                    .child(small_action_btn(
                                        "set-open-model",
                                        "Open",
                                        t,
                                        false,
                                        move || ctrl_open_model.open_model_dir(),
                                    ))
                                    .child(small_action_btn(
                                        "set-recheck-model",
                                        "Verify",
                                        t,
                                        false,
                                        move || ctrl_recheck_model.recheck_model_dir(),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.0))
                                    .mt(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(7.0))
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .size(px(8.0))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(match snap.model_status {
                                                        ModelStatus::Ready { .. } => t.success,
                                                        ModelStatus::Error(_) => t.danger,
                                                        ModelStatus::Missing => t.warning,
                                                        _ => t.accent,
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .truncate()
                                                    .text_color(match snap.model_status {
                                                        ModelStatus::Error(_) => t.danger,
                                                        _ => t.text_secondary,
                                                    })
                                                    .child(snap.model_status.summary()),
                                            ),
                                    )
                                    .child(if is_model_busy {
                                        div()
                                            .id("set-cancel-dl")
                                            .flex_shrink_0()
                                            .px(px(12.0))
                                            .h(px(30.0))
                                            .flex()
                                            .items_center()
                                            .rounded(px(8.0))
                                            .bg(t.danger_soft)
                                            .border_1()
                                            .border_color(t.danger)
                                            .cursor_pointer()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.danger)
                                            .child("Cancel Download")
                                            .on_click(move |_, _, _| {
                                                ctrl_cancel_dl.cancel_model_download();
                                            })
                                            .into_any_element()
                                    } else {
                                        div()
                                            .id("set-dl-model")
                                            .flex_shrink_0()
                                            .px(px(12.0))
                                            .h(px(30.0))
                                            .flex()
                                            .items_center()
                                            .rounded(px(8.0))
                                            .bg(if snap.model_status.is_ready() {
                                                t.bg_surface_hover
                                            } else {
                                                t.accent
                                            })
                                            .border_1()
                                            .border_color(if snap.model_status.is_ready() {
                                                t.border_strong
                                            } else {
                                                t.accent
                                            })
                                            .cursor_pointer()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if snap.model_status.is_ready() {
                                                t.text_primary
                                            } else {
                                                t.accent_text
                                            })
                                            .child(if snap.model_status.is_ready() {
                                                "Reload Model"
                                            } else {
                                                "Download Model"
                                            })
                                            .on_click(move |_, _, _| {
                                                if is_model_ready {
                                                    ctrl_dl_model.load_model_in_background();
                                                } else {
                                                    ctrl_dl_model.start_model_download();
                                                }
                                            })
                                            .into_any_element()
                                    }),
                            )
                            .when(
                                matches!(snap.model_status, ModelStatus::Downloading { .. }),
                                |el| {
                                    el.child(
                                        div()
                                            .w_full()
                                            .h(px(6.0))
                                            .rounded_full()
                                            .bg(t.bg_input)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(dl_fraction.clamp(0.02, 1.0)))
                                                    .rounded_full()
                                                    .bg(t.accent),
                                            ),
                                    )
                                },
                            ),
                    )
                    // Divider
                    .child(div().w_full().h(px(1.0)).bg(t.border))
                    // Data directory
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .child("Application Data & Recordings Storage"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(t.text_muted)
                                    .child("Stores your saved WAV recordings, SQLite transcription history, and configuration file."),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(t.bg_input)
                                            .border_1()
                                            .border_color(t.border)
                                            .text_xs()
                                            .text_color(t.text_primary)
                                            .truncate()
                                            .child(cfg.data_dir.display().to_string()),
                                    )
                                    .child(small_action_btn(
                                        "set-pick-data",
                                        "Change Folder…",
                                        t,
                                        false,
                                        move || ctrl_pick_data.choose_data_dir(),
                                    ))
                                    .child(small_action_btn(
                                        "set-open-data",
                                        "Open Folder",
                                        t,
                                        false,
                                        move || ctrl_open_data.open_data_dir(),
                                    )),
                            ),
                    ),
            )
            // 2. Recording & Hotkeys
            .child(
                settings_card("Recording & Global Hotkeys", t)
                    .child(self.setting_row(
                        "Recording Mode",
                        "Choose Push-to-Talk (hold hotkey) or Toggle (press to start/stop).",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(self.mode_btn("Push-to-Talk", RecordingMode::PushToTalk, cfg.recording_mode, t))
                            .child(self.mode_btn("Toggle", RecordingMode::Toggle, cfg.recording_mode, t)),
                    ))
                    .child(self.setting_row(
                        "Global Record Hotkey",
                        "Works from any Windows app even when VoiceFlow is minimized.",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(5.0))
                            .children(["Ctrl+Shift+Space", "Ctrl+Alt+Space", "Alt+Space", "F9"].into_iter().map(|hk| {
                                let active = cfg.record_hotkey == hk;
                                let c = self.controller.clone();
                                choice_chip(SharedString::from(format!("hk-{hk}")), hk, active, t, move || {
                                    let val = hk.to_string();
                                    c.update_config(|cfg| cfg.record_hotkey = val);
                                })
                            })),
                    ))
                    .child(self.setting_row(
                        "Copy Last Hotkey",
                        "Global shortcut to copy the latest transcription to clipboard.",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(5.0))
                            .children(["Ctrl+Shift+C", "Ctrl+Alt+C", "F10"].into_iter().map(|hk| {
                                let active = cfg.copy_last_hotkey == hk;
                                let c = self.controller.clone();
                                choice_chip(SharedString::from(format!("cp-{hk}")), hk, active, t, move || {
                                    let val = hk.to_string();
                                    c.update_config(|cfg| cfg.copy_last_hotkey = val);
                                })
                            })),
                    ))
                    .child(self.toggle_row(
                        "Cancel with Escape",
                        "Press Escape while recording to cancel without saving or inserting text.",
                        cfg.escape_to_cancel,
                        t,
                        "tog-esc",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.escape_to_cancel = !cfg.escape_to_cancel)
                        },
                    ))
                    .child(self.toggle_row(
                        "Auto-stop on Silence",
                        "Automatically stop and finalize after consecutive silence (default: 10s).",
                        cfg.auto_stop_on_silence,
                        t,
                        "tog-silence",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.auto_stop_on_silence = !cfg.auto_stop_on_silence)
                        },
                    ))
                    .child(self.setting_row(
                        "Silence Timeout",
                        "Seconds of continuous silence before stopping automatically.",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(5.0))
                            .children([5_u32, 10, 15, 20, 30].into_iter().map(|secs| {
                                let active = cfg.silence_timeout_secs == secs;
                                let c = self.controller.clone();
                                let label = if secs == 10 {
                                    "10s (default)".to_string()
                                } else {
                                    format!("{secs}s")
                                };
                                choice_chip(
                                    SharedString::from(format!("sil-{secs}")),
                                    label,
                                    active,
                                    t,
                                    move || {
                                        c.update_config(|cfg| cfg.silence_timeout_secs = secs);
                                    },
                                )
                            })),
                    )),
            )
            // 3. Microphone
            .child(
                settings_card("Microphone", t)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child("Select your preferred input device or use the Windows default."),
                            )
                            .child(small_action_btn(
                                "mic-refresh",
                                "Refresh Devices",
                                t,
                                false,
                                move || ctrl_refresh_mic.refresh_microphones(),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child({
                                let active = cfg.selected_microphone.is_none();
                                let c = self.controller.clone();
                                choice_chip("mic-default", "System Default", active, t, move || {
                                    c.update_config(|cfg| cfg.selected_microphone = None);
                                })
                            })
                            .children(snap.microphones.iter().enumerate().map(|(i, mic)| {
                                let active = cfg.selected_microphone.as_deref() == Some(mic.as_str());
                                let mic_val = mic.clone();
                                let c = self.controller.clone();
                                choice_chip(
                                    SharedString::from(format!("mic-{i}")),
                                    mic.clone(),
                                    active,
                                    t,
                                    move || {
                                        let m = mic_val.clone();
                                        c.update_config(|cfg| cfg.selected_microphone = Some(m));
                                    },
                                )
                            })),
                    ),
            )
            // 4. Text Output & Clipboard
            .child(
                settings_card("Text Output & Clipboard", t)
                    .child(self.toggle_row(
                        "Insert Text Automatically",
                        "Type the final transcription directly into whichever app or text field is active.",
                        cfg.auto_insert_text,
                        t,
                        "tog-autoinsert",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.auto_insert_text = !cfg.auto_insert_text)
                        },
                    ))
                    .child(self.toggle_row(
                        "Live Typing While Speaking",
                        "Append finalized sentences live into your active app without deleting or rewriting.",
                        cfg.live_insert_while_speaking,
                        t,
                        "tog-livetype",
                        {
                            let c = self.controller.clone();
                            move || {
                                c.update_config(|cfg| {
                                    cfg.live_insert_while_speaking = !cfg.live_insert_while_speaking
                                })
                            }
                        },
                    ))
                    .child(self.setting_row(
                        "Insertion Method",
                        "Direct Unicode preserves Persian, ZWNJ, and English without altering clipboard.",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(self.insert_btn("Direct Unicode", InsertMethod::UnicodeInput, cfg.insert_method, t))
                            .child(self.insert_btn("Clipboard Paste", InsertMethod::ClipboardPaste, cfg.insert_method, t)),
                    ))
                    .child(self.toggle_row(
                        "Auto-copy to Clipboard",
                        "Automatically place every completed transcription on the Windows clipboard.",
                        cfg.auto_copy_clipboard,
                        t,
                        "tog-autocopy",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.auto_copy_clipboard = !cfg.auto_copy_clipboard)
                        },
                    ))
                    .child(self.toggle_row(
                        "Append Trailing Space",
                        "Adds a single space after inserted text for consecutive dictations.",
                        cfg.append_trailing_space,
                        t,
                        "tog-space",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.append_trailing_space = !cfg.append_trailing_space)
                        },
                    )),
            )
            // 5. Floating Widget & System
            .child(
                settings_card("Floating Widget & Windows Integration", t)
                    .child(self.toggle_row(
                        "Show Floating Widget",
                        "Movable always-on-top liquid-glass pill. Drag anywhere to reposition.",
                        snap.widget_visible,
                        t,
                        "tog-widget",
                        {
                            let c = self.controller.clone();
                            move || c.toggle_widget_visibility()
                        },
                    ))
                    .child(self.setting_row(
                        "Widget Position",
                        "Reset the floating glass pill back to the top-center of your primary screen.",
                        t,
                        small_action_btn("set-reset-widget-pos", "Reset to Top-Center", t, false, {
                            let c = self.controller.clone();
                            move || c.reset_widget_position()
                        }),
                    ))
                    .child(self.toggle_row(
                        "Launch at Windows Startup",
                        "Automatically start VoiceFlow minimized to the system tray on sign-in.",
                        cfg.launch_at_startup,
                        t,
                        "tog-startup",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.launch_at_startup = !cfg.launch_at_startup)
                        },
                    ))
                    .child(self.toggle_row(
                        "Minimize to Tray on Close",
                        "Closing the main window keeps VoiceFlow running lightly in the background.",
                        cfg.minimize_to_tray_on_close,
                        t,
                        "tog-trayclose",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.minimize_to_tray_on_close = !cfg.minimize_to_tray_on_close)
                        },
                    )),
            )
            // 6. Performance
            .child(
                settings_card("Performance", t)
                    .child(self.setting_row(
                        "CPU Threads",
                        "Threads used during active transcription (0% CPU when idle).",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(5.0))
                            .children([1_usize, 2, 4, 6].into_iter().map(|n| {
                                let active = cfg.asr_threads == n;
                                let c = self.controller.clone();
                                let ready = snap.model_status.is_ready();
                                choice_chip(
                                    SharedString::from(format!("thr-{n}")),
                                    format!("{n}"),
                                    active,
                                    t,
                                    move || {
                                        c.update_config(|cfg| cfg.asr_threads = n);
                                        if ready {
                                            c.load_model_in_background();
                                        }
                                    },
                                )
                            })),
                    ))
                    .child(self.setting_row(
                        "Decoding Beam Size",
                        "Higher beam size improves accuracy slightly; 1 is fastest.",
                        t,
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(5.0))
                            .children([(1_usize, "1 (Fast)"), (2, "2 (Balanced)"), (4, "4 (Accurate)")].into_iter().map(|(b, lbl)| {
                                let active = cfg.beam_size == b;
                                let c = self.controller.clone();
                                choice_chip(
                                    SharedString::from(format!("beam-{b}")),
                                    lbl,
                                    active,
                                    t,
                                    move || c.update_config(|cfg| cfg.beam_size = b),
                                )
                            })),
                    ))
                    .child(self.toggle_row(
                        "Low-CPU Mode",
                        "Spaces out live re-decodes to save battery/CPU on lighter hardware.",
                        cfg.low_cpu_mode,
                        t,
                        "tog-lowcpu",
                        {
                            let c = self.controller.clone();
                            move || c.update_config(|cfg| cfg.low_cpu_mode = !cfg.low_cpu_mode)
                        },
                    )),
            )
            // 7. Privacy Notice
            .child(
                div()
                    .w_full()
                    .p(px(14.0))
                    .rounded(px(12.0))
                    .bg(t.bg_surface)
                    .border_1()
                    .border_color(t.border)
                    .text_xs()
                    .text_color(t.text_muted)
                    .child("100% Local & Private: VoiceFlow runs TinyASR entirely on your computer. No accounts, no cloud services, no telemetry, and no AI rewriting — only faithful offline speech-to-text transcription."),
            )
    }

    fn mode_btn(
        &self,
        label: &'static str,
        mode: RecordingMode,
        current: RecordingMode,
        t: Theme,
    ) -> impl IntoElement {
        let c = self.controller.clone();
        choice_chip(
            SharedString::from(format!("mode-{label}")),
            label,
            mode == current,
            t,
            move || c.set_recording_mode(mode),
        )
    }

    fn insert_btn(
        &self,
        label: &'static str,
        method: InsertMethod,
        current: InsertMethod,
        t: Theme,
    ) -> impl IntoElement {
        let c = self.controller.clone();
        choice_chip(
            SharedString::from(format!("ins-{label}")),
            label,
            method == current,
            t,
            move || c.set_insert_method(method),
        )
    }

    fn setting_row(
        &self,
        title: &'static str,
        desc: &'static str,
        t: Theme,
        control: impl IntoElement,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(t.text_muted)
                            .child(desc),
                    ),
            )
            .child(control)
    }

    fn toggle_row(
        &self,
        title: &'static str,
        desc: &'static str,
        value: bool,
        t: Theme,
        id: &'static str,
        on_toggle: impl Fn() + 'static,
    ) -> impl IntoElement {
        let toggle = div()
            .id(id)
            .w(px(42.0))
            .h(px(24.0))
            .p(px(3.0))
            .rounded_full()
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_end()
            .when(!value, |el| el.justify_start())
            .bg(if value { t.accent } else { t.border_strong })
            .on_click(move |_, _, _| on_toggle())
            .child(
                div()
                    .size(px(18.0))
                    .rounded_full()
                    .bg(gpui::white()),
            );

        self.setting_row(title, desc, t, toggle)
    }
}

fn settings_card(title: &'static str, t: Theme) -> gpui::Div {
    div()
        .w_full()
        .p(px(18.0))
        .rounded(px(14.0))
        .bg(t.bg_surface)
        .border_1()
        .border_color(t.border)
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .text_color(t.text_primary)
                .child(title),
        )
}

fn choice_chip(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    t: Theme,
    on_click: impl Fn() + 'static,
) -> impl IntoElement {
    div()
        .id(id.into())
        .px(px(10.0))
        .h(px(28.0))
        .flex()
        .items_center()
        .rounded(px(7.0))
        .cursor_pointer()
        .bg(if active { t.accent_soft } else { t.bg_input })
        .border_1()
        .border_color(if active { t.accent } else { t.border })
        .hover(|s| {
            if active {
                s
            } else {
                s.bg(t.bg_surface_hover)
            }
        })
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active { t.accent } else { t.text_secondary })
        .child(label.into())
        .on_click(move |_, _, _| on_click())
}

fn small_action_btn(
    id: impl Into<SharedString>,
    label: &'static str,
    t: Theme,
    danger: bool,
    on_click: impl Fn() + 'static,
) -> impl IntoElement {
    div()
        .id(id.into())
        .px(px(10.0))
        .h(px(28.0))
        .flex()
        .items_center()
        .rounded(px(7.0))
        .cursor_pointer()
        .bg(t.bg_surface_elevated)
        .border_1()
        .border_color(t.border)
        .hover(|s| {
            s.bg(if danger {
                t.danger_soft
            } else {
                t.bg_surface_hover
            })
            .border_color(if danger { t.danger } else { t.border_strong })
        })
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(if danger { t.danger } else { t.text_primary })
        .child(label)
        .on_click(move |_, _, _| on_click())
}

fn split_last_word_home(s: &str) -> (String, String) {
    let trimmed = s.trim_end();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    if let Some(idx) = trimmed.rfind(' ') {
        (s[..=idx].to_string(), s[idx + 1..].to_string())
    } else {
        (String::new(), s.to_string())
    }
}

fn extract_win32_hwnd(window: &Window) -> isize {
    match HasWindowHandle::window_handle(window) {
        Ok(handle) => match handle.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get(),
            _ => 0,
        },
        Err(_) => 0,
    }
}

impl Render for MainWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hwnd == 0 {
            self.hwnd = extract_win32_hwnd(window);
        }

        let snap = self.controller.snapshot();
        let t = Theme::for_mode(snap.config.theme);

        let content = match self.active_tab {
            ActiveTab::Home => self.render_home(&snap, t, cx).into_any_element(),
            ActiveTab::History => self.render_history(&snap, t, cx).into_any_element(),
            ActiveTab::Settings => self.render_settings(&snap, t).into_any_element(),
        };

        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(t.bg_app)
            .text_color(t.text_primary)
            .child(self.render_sidebar(&snap, t, cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .relative()
                    .child(content)
                    // Floating toast notification at bottom-right
                    .when_some(snap.toast.clone(), |el, (msg, is_err)| {
                        el.child(
                            div()
                                .absolute()
                                .bottom(px(16.0))
                                .right(px(20.0))
                                .px(px(14.0))
                                .py(px(9.0))
                                .rounded(px(9.0))
                                .bg(if is_err { t.danger } else { t.bg_surface_elevated })
                                .border_1()
                                .border_color(if is_err { t.danger } else { t.accent })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_err {
                                    gpui::white()
                                } else {
                                    t.text_primary
                                })
                                .child(msg),
                        )
                    }),
            )
    }
}
