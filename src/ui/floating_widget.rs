use crate::config::{contains_rtl, format_duration};
use crate::controller::{AppController, RecordingState};
use crate::ui::theme::Theme;
use crate::windows_integration::{
    configure_floating_widget_hwnd, default_widget_anchor, get_cursor_pos, is_left_mouse_down,
    position_widget_around_anchor,
};
use gpui::{
    Context, FontWeight, Hsla, MouseButton, SharedString, Window, div, prelude::*, px, rgba, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const COLLAPSED_W: f32 = 136.0;
pub const COLLAPSED_H: f32 = 36.0;
pub const EXPANDED_W: f32 = 476.0;
pub const EXPANDED_H: f32 = 114.0;

const EXPAND_DURATION_SECS: f32 = 0.40;
const COLLAPSE_DURATION_SECS: f32 = 0.32;
const WORD_FADE_SECS: f32 = 0.45;

pub struct FloatingWidgetView {
    controller: Arc<AppController>,
    last_version: u64,
    win32_configured: bool,
    last_dark: bool,
    hovered: bool,
    hover_leave_at: Option<Instant>,
    // User-movable anchor in physical screen pixels: (horizontal center, top edge)
    anchor_center_x: i32,
    anchor_top_y: i32,
    last_scale: f32,
    // Direct Win32 screen-cursor dragging (works reliably with WS_EX_NOACTIVATE!)
    dragging: bool,
    drag_moved: bool,
    drag_start_cursor: (i32, i32),
    drag_start_anchor: (i32, i32),
    drag_started_collapsed: bool,
    // Smooth hover morph state
    expand_t: f32,
    rendered_ease: f32,
    // Fluid audio waveform state
    smooth_level: f32,
    wave_phase: f32,
    // Smooth typewriter + word reveal state
    target_preview: String,
    shown_chars: usize,
    char_accum: f32,
    word_prefix: String,
    word_fresh: String,
    word_fade_t: f32,
    last_frame_at: Instant,
    pub hwnd: isize,
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smootherstep(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * x * (x * (x * 6.0 - 15.0) + 10.0)
}

fn ease_out_cubic(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn tail_window(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let skip = total - max_chars;
    let slice: String = s.chars().skip(skip).collect();
    if let Some(sp) = slice.find(' ') {
        format!("…{}", &slice[sp..])
    } else {
        format!("…{slice}")
    }
}

fn split_at_last_word(s: &str) -> (String, String) {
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

impl FloatingWidgetView {
    pub fn new(controller: Arc<AppController>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snap = controller.snapshot();
        let last_version = snap.version;
        let last_dark = Theme::for_mode(snap.config.theme).is_dark;
        let hwnd = extract_win32_hwnd(window);
        let scale = window.scale_factor();
        let (anchor_center_x, anchor_top_y) = snap
            .config
            .widget_position
            .unwrap_or_else(|| default_widget_anchor(scale));

        if hwnd != 0 {
            configure_floating_widget_hwnd(hwnd, last_dark);
            window.resize(size(px(COLLAPSED_W), px(COLLAPSED_H)));
            position_widget_around_anchor(
                hwnd,
                anchor_center_x,
                anchor_top_y,
                COLLAPSED_W,
                COLLAPSED_H,
                scale,
                true,
            );
        }

        // Smooth 60fps ticker while dragging, morphing, recording, or revealing text;
        // drops back to calm 100ms when idle so CPU stays near 0%.
        let ctrl = controller.clone();
        cx.spawn(async move |this, cx| {
            let mut seen = last_version;
            loop {
                let needs_60fps = this
                    .read_with(cx, |v, _| {
                        let target = if v.hovered { 1.0 } else { 0.0 };
                        let morphing = (target - v.expand_t).abs() > 0.001;
                        let target_len = v.target_preview.chars().count();
                        let typing = v.shown_chars < target_len || v.word_fade_t < 1.0;
                        let is_rec = ctrl.snapshot().recording.is_recording();
                        v.dragging || morphing || typing || is_rec || v.hover_leave_at.is_some()
                    })
                    .unwrap_or(false);

                cx.background_executor()
                    .timer(Duration::from_millis(if needs_60fps { 16 } else { 100 }))
                    .await;

                let ver = ctrl.version();
                let snap_rec = ctrl.snapshot().recording;
                let live_level = match &snap_rec {
                    RecordingState::Recording { level, .. } => *level,
                    _ => 0.0,
                };
                let is_rec = snap_rec.is_recording();
                let live_preview = snap_rec.live_preview();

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

                    // --- Direct Win32 cursor drag loop (works 100% with WS_EX_NOACTIVATE!) ---
                    if view.dragging {
                        view.hover_leave_at = None;
                        if is_left_mouse_down() {
                            if let Some((cx_pos, cy_pos)) = get_cursor_pos() {
                                let dx = cx_pos - view.drag_start_cursor.0;
                                let dy = cy_pos - view.drag_start_cursor.1;
                                if dx.abs() > 4 || dy.abs() > 4 {
                                    view.drag_moved = true;
                                }
                                if view.drag_moved {
                                    view.anchor_center_x = view.drag_start_anchor.0 + dx;
                                    view.anchor_top_y = view.drag_start_anchor.1 + dy;
                                    // Reposition immediately in OS screen space for 60fps smoothness
                                    let ease = smootherstep(view.expand_t);
                                    let w = lerp(COLLAPSED_W, EXPANDED_W, ease);
                                    let h = lerp(COLLAPSED_H, EXPANDED_H, ease);
                                    position_widget_around_anchor(
                                        view.hwnd,
                                        view.anchor_center_x,
                                        view.anchor_top_y,
                                        w,
                                        h,
                                        view.last_scale,
                                        true,
                                    );
                                    dirty = true;
                                }
                            }
                        } else {
                            // Mouse released!
                            view.dragging = false;
                            if view.drag_moved {
                                view.controller
                                    .save_widget_anchor(view.anchor_center_x, view.anchor_top_y);
                            } else if view.drag_started_collapsed {
                                // Quick click without dragging toggles recording cleanly
                                view.controller.toggle_recording();
                            }
                            view.drag_moved = false;
                            dirty = true;
                        }
                    }

                    // Debounced collapse when pointer leaves (paused while dragging)
                    if !view.dragging
                        && let Some(left_at) = view.hover_leave_at
                        && left_at.elapsed() >= Duration::from_millis(280)
                    {
                        view.hover_leave_at = None;
                        view.hovered = false;
                        dirty = true;
                    }

                    // Smooth hover expand/collapse timeline
                    let target_expand = if view.hovered { 1.0 } else { 0.0 };
                    if view.expand_t < target_expand {
                        view.expand_t =
                            (view.expand_t + dt / EXPAND_DURATION_SECS).min(target_expand);
                        dirty = true;
                    } else if view.expand_t > target_expand {
                        view.expand_t =
                            (view.expand_t - dt / COLLAPSE_DURATION_SECS).max(target_expand);
                        dirty = true;
                    }

                    // Smooth microphone level follower for organic liquid wave motion
                    let lvl_speed = if live_level > view.smooth_level {
                        16.0
                    } else {
                        6.5
                    };
                    let lvl_factor = 1.0 - (-lvl_speed * dt).exp();
                    view.smooth_level += (live_level - view.smooth_level) * lvl_factor;
                    if view.smooth_level < 0.003 && live_level == 0.0 {
                        view.smooth_level = 0.0;
                    }

                    let phase_speed = if is_rec { 7.5 } else { 2.1 };
                    view.wave_phase =
                        (view.wave_phase + phase_speed * dt) % (std::f32::consts::TAU * 100.0);
                    dirty = true; // Keep the gentle ambient liquid wave alive smoothly

                    // Smooth typewriter reveal
                    if live_preview != view.target_preview {
                        let common = common_prefix_chars(&view.target_preview, &live_preview);
                        view.shown_chars = view.shown_chars.min(common);
                        view.target_preview = live_preview;
                        if view.target_preview.is_empty() {
                            view.shown_chars = 0;
                            view.char_accum = 0.0;
                            view.word_prefix.clear();
                            view.word_fresh.clear();
                            view.word_fade_t = 1.0;
                        }
                        dirty = true;
                    }

                    let target_len = view.target_preview.chars().count();
                    if view.shown_chars < target_len {
                        let backlog = (target_len - view.shown_chars) as f32;
                        let chars_per_sec = (42.0 + backlog * 3.0).clamp(42.0, 150.0);
                        view.char_accum += chars_per_sec * dt;
                        let step = view.char_accum.floor() as usize;
                        if step > 0 {
                            view.char_accum -= step as f32;
                            view.shown_chars = (view.shown_chars + step).min(target_len);
                            let visible = take_chars(&view.target_preview, view.shown_chars);
                            let (pref, fresh) = split_at_last_word(&visible);
                            if fresh != view.word_fresh {
                                view.word_fade_t = 0.0;
                            }
                            view.word_prefix = pref;
                            view.word_fresh = fresh;
                            dirty = true;
                        }
                    }

                    if view.word_fade_t < 1.0 {
                        view.word_fade_t = (view.word_fade_t + dt / WORD_FADE_SECS).min(1.0);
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
            win32_configured: hwnd != 0,
            last_dark,
            hovered: false,
            hover_leave_at: None,
            anchor_center_x,
            anchor_top_y,
            last_scale: scale,
            dragging: false,
            drag_moved: false,
            drag_start_cursor: (0, 0),
            drag_start_anchor: (anchor_center_x, anchor_top_y),
            drag_started_collapsed: false,
            expand_t: 0.0,
            rendered_ease: 0.0,
            smooth_level: 0.0,
            wave_phase: 0.0,
            target_preview: String::new(),
            shown_chars: 0,
            char_accum: 0.0,
            word_prefix: String::new(),
            word_fresh: String::new(),
            word_fade_t: 1.0,
            last_frame_at: Instant::now(),
            hwnd,
        }
    }

    fn begin_drag(&mut self, collapsed: bool) {
        if let Some(pos) = get_cursor_pos() {
            self.dragging = true;
            self.drag_moved = false;
            self.drag_start_cursor = pos;
            self.drag_start_anchor = (self.anchor_center_x, self.anchor_top_y);
            self.drag_started_collapsed = collapsed;
            self.hover_leave_at = None;
        }
    }

    pub fn sync_position_from_anchor(&mut self, window: &mut Window) {
        let ease = smootherstep(self.expand_t);
        self.apply_geometry_for(window, ease);
    }

    pub fn reset_to_top_center(&mut self, window: &mut Window) {
        let (cx, ty) = default_widget_anchor(window.scale_factor());
        self.anchor_center_x = cx;
        self.anchor_top_y = ty;
        let ease = smootherstep(self.expand_t);
        self.apply_geometry_for(window, ease);
    }

    fn apply_geometry_for(&mut self, window: &mut Window, ease: f32) {
        self.last_scale = window.scale_factor();
        let w = lerp(COLLAPSED_W, EXPANDED_W, ease);
        let h = lerp(COLLAPSED_H, EXPANDED_H, ease);
        window.resize(size(px(w), px(h)));
        position_widget_around_anchor(
            self.hwnd,
            self.anchor_center_x,
            self.anchor_top_y,
            w,
            h,
            self.last_scale,
            true,
        );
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

fn with_alpha(mut color: Hsla, alpha: f32) -> Hsla {
    color.a = (color.a * alpha).clamp(0.0, 1.0);
    color
}

fn lerp_color(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Hsla {
        h: lerp(a.h, b.h, t),
        s: lerp(a.s, b.s, t),
        l: lerp(a.l, b.l, t),
        a: lerp(a.a, b.a, t),
    }
}

/// Lush 9-bar symmetric liquid-glass waveform:
/// - Smooth bell-curve taper at edges
/// - Dual-harmonic organic motion so it feels fluid and alive when speaking
/// - Gentle glassy shimmer when idle (clearly shows speaking vs idle at a glance)
fn render_liquid_wave(
    level: f32,
    is_rec: bool,
    phase: f32,
    primary_color: Hsla,
    edge_color: Hsla,
    compact: bool,
) -> impl IntoElement {
    let weights: [f32; 9] = [0.28, 0.52, 0.78, 0.94, 1.0, 0.94, 0.78, 0.52, 0.28];
    let max_h = if compact { 20.0 } else { 18.0 };
    let bar_w = if compact { 3.5 } else { 3.0 };
    let gap = if compact { 4.5 } else { 3.5 };

    let bars = weights.into_iter().enumerate().map(|(i, w)| {
        let h1 = (phase + i as f32 * 0.65).sin() * 0.5 + 0.5;
        let h2 = (phase * 1.6 - i as f32 * 0.45).cos() * 0.5 + 0.5;
        let wave = (h1 * 0.65 + h2 * 0.35).clamp(0.0, 1.0);

        let h_px = if is_rec {
            let energy = (level * 1.35).clamp(0.16, 1.0);
            4.0 + ((max_h - 4.0) * energy * w * (0.35 + 0.65 * wave))
        } else {
            // Serene liquid ripple when idle
            3.5 + (5.0 * w * (0.35 + 0.65 * wave))
        };

        let bar_col = lerp_color(edge_color, primary_color, w);
        div()
            .w(px(bar_w))
            .h(px(h_px))
            .rounded_full()
            .bg(bar_col)
    });

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(gap))
        .h(px(max_h + 2.0))
        .flex_shrink_0()
        .children(bars)
}

impl Render for FloatingWidgetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snap = self.controller.snapshot();
        let t = Theme::for_mode(snap.config.theme);
        let ease = smootherstep(self.expand_t);

        if !self.win32_configured {
            let h = extract_win32_hwnd(window);
            if h != 0 {
                self.hwnd = h;
                configure_floating_widget_hwnd(h, t.is_dark);
                self.apply_geometry_for(window, ease);
                self.win32_configured = true;
                self.last_dark = t.is_dark;
                self.rendered_ease = ease;
            }
        } else if self.last_dark != t.is_dark {
            configure_floating_widget_hwnd(self.hwnd, t.is_dark);
            self.last_dark = t.is_dark;
        }

        if (ease - self.rendered_ease).abs() > 0.001 {
            self.apply_geometry_for(window, ease);
            self.rendered_ease = ease;
        }

        let cur_w = lerp(COLLAPSED_W, EXPANDED_W, ease);
        let cur_h = lerp(COLLAPSED_H, EXPANDED_H, ease);
        let cur_radius = lerp(12.0, 14.0, ease);

        let is_rec = snap.recording.is_recording();
        let is_finalizing = matches!(snap.recording, RecordingState::Finalizing);
        let silence_rem = snap.recording.silence_warning_remaining();

        let (elapsed_secs, lang_badge) = match &snap.recording {
            RecordingState::Recording {
                elapsed_secs,
                detected_lang,
                ..
            } => (*elapsed_secs, detected_lang.to_uppercase()),
            _ => (
                0.0,
                match snap.config.language_mode {
                    crate::config::LanguageMode::Auto => "EN/FA".to_string(),
                    crate::config::LanguageMode::Persian => "FA".to_string(),
                    crate::config::LanguageMode::English => "EN".to_string(),
                },
            ),
        };

        let dot_pulse = (self.wave_phase.sin() * 0.5 + 0.5).clamp(0.0, 1.0);

        // Luminous liquid-glass wave colors
        let (wave_primary, wave_edge): (Hsla, Hsla) = if silence_rem.is_some() {
            (t.warning, with_alpha(t.warning, 0.55))
        } else if is_rec {
            if self.smooth_level > 0.06 {
                // Vibrant cyan/teal glow when actively speaking
                (rgb_hsla(0x5EEAD4), rgb_hsla(0x0EA5E9))
            } else {
                // Soft coral pulse when listening quietly
                (rgb_hsla(0xFB7185), rgb_hsla(0xF43F5E))
            }
        } else if t.is_dark {
            (rgba(0xF8FAFCC8).into(), rgba(0x94A3B888).into())
        } else {
            (rgba(0x0F172AC0).into(), rgba(0x47556980).into())
        };

        // Layered Liquid Glass surface (balanced translucency + real Windows blur + specular top sheen)
        let glass_bg = if t.is_dark {
            rgba(0x0F172AD8)
        } else {
            rgba(0xF8FAFCE0)
        };
        let glass_border: Hsla = if silence_rem.is_some() {
            t.warning
        } else if is_rec {
            lerp_color(rgba(0xFB7185A8).into(), rgba(0x5EEAD4C8).into(), self.smooth_level.clamp(0.0, 1.0))
        } else if t.is_dark {
            lerp_color(rgba(0xFFFFFF4A).into(), rgba(0x5EEAD475).into(), ease * 0.5)
        } else {
            rgba(0x0F172A2C).into()
        };
        let top_sheen: Hsla = if t.is_dark {
            rgba(0xFFFFFF32).into()
        } else {
            rgba(0xFFFFFFB0).into()
        };

        let entity_hover = cx.entity().clone();
        let on_hover = move |is_hovered: &bool, _window: &mut Window, cx: &mut gpui::App| {
            let h = *is_hovered;
            entity_hover.update(cx, |view, cx| {
                if h {
                    view.hover_leave_at = None;
                    if !view.hovered {
                        view.hovered = true;
                        view.last_frame_at = Instant::now();
                        cx.notify();
                    }
                } else if !view.dragging && view.hovered && view.hover_leave_at.is_none() {
                    view.hover_leave_at = Some(Instant::now());
                }
            });
        };

        let collapsed_alpha = (1.0 - ease / 0.36).clamp(0.0, 1.0);
        let expanded_alpha = ease_out_cubic(((ease - 0.32) / 0.68).clamp(0.0, 1.0));
        let top_glide_y = (1.0 - expanded_alpha) * 10.0;
        let preview_glide_y = (1.0 - expanded_alpha) * 14.0;

        // --- COLLAPSED LIQUID-GLASS WAVE PILL (wave only — clean, minimal, draggable!) ---
        if expanded_alpha < 0.02 {
            let entity_drag = cx.entity().clone();
            return div()
                .id("island-collapsed")
                .relative()
                .w(px(cur_w))
                .h(px(cur_h))
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .rounded(px(cur_radius))
                .bg(glass_bg)
                .border_1()
                .border_color(glass_border)
                .overflow_hidden()
                .cursor_grab()
                .on_hover(on_hover)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    entity_drag.update(cx, |view, _| view.begin_drag(true));
                })
                // Subtle top specular glass reflection
                .child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(12.0))
                        .right(px(12.0))
                        .h(px(1.0))
                        .bg(with_alpha(top_sheen, collapsed_alpha)),
                )
                .child(render_liquid_wave(
                    self.smooth_level,
                    is_rec,
                    self.wave_phase,
                    with_alpha(wave_primary, collapsed_alpha),
                    with_alpha(wave_edge, collapsed_alpha),
                    true,
                ))
                .when_some(silence_rem, |el, rem| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(with_alpha(t.warning, collapsed_alpha))
                            .child(format!("{}s", rem.ceil() as u32)),
                    )
                })
                .into_any_element();
        }

        // --- EXPANDED LIQUID-GLASS ISLAND (revealed smoothly on hover, draggable anywhere!) ---
        let status_text = if is_finalizing {
            "Finalizing…".to_string()
        } else if let Some(rem) = silence_rem {
            format!("Silence · {}s", rem.ceil() as u32)
        } else if is_rec {
            format!("Live · {}", format_duration(elapsed_secs))
        } else if !snap.model_status.is_ready() {
            "Model needed".to_string()
        } else {
            format!("Ready · {}", snap.config.record_hotkey)
        };

        let status_color = with_alpha(
            if silence_rem.is_some() {
                t.warning
            } else if is_rec {
                t.danger
            } else if is_finalizing {
                t.accent
            } else {
                t.text_primary
            },
            expanded_alpha,
        );

        let is_live_text = self.shown_chars > 0 && !self.target_preview.is_empty();
        let live_full = take_chars(&self.target_preview, self.shown_chars);
        let fallback_text = if is_rec {
            "Listening… finalized sentences append live into your app".to_string()
        } else if is_finalizing {
            "Completing transcription…".to_string()
        } else if let Some(last) = &snap.latest_entry {
            tail_window(&last.text, 64)
        } else {
            "Drag to move anywhere · Click record or press hotkey".to_string()
        };
        let display_is_rtl = contains_rtl(if is_live_text {
            &self.target_preview
        } else {
            &fallback_text
        });
        let has_content = is_live_text || snap.latest_entry.is_some();
        let has_latest = snap.latest_entry.is_some();

        let prefix_display = tail_window(&self.word_prefix, 48);
        let fresh_display = self.word_fresh.clone();
        let word_ease = smootherstep(self.word_fade_t);
        let fresh_color = with_alpha(
            lerp_color(t.accent_hover, t.text_primary, word_ease),
            expanded_alpha * lerp(0.30, 1.0, word_ease),
        );
        let stable_color = with_alpha(t.text_primary, expanded_alpha);

        let ctrl_toggle = self.controller.clone();
        let ctrl_cancel = self.controller.clone();
        let ctrl_copy = self.controller.clone();
        let ctrl_open = self.controller.clone();
        let ctrl_hide = self.controller.clone();
        let entity_drag = cx.entity().clone();

        let btn_bg = with_alpha(
            if t.is_dark {
                rgba(0xFFFFFF1E).into()
            } else {
                rgba(0x0F172A12).into()
            },
            expanded_alpha,
        );

        div()
            .id("island-expanded")
            .relative()
            .w(px(cur_w))
            .h(px(cur_h))
            .flex()
            .flex_col()
            .justify_between()
            .bg(if t.is_dark {
                rgba(0x0F172AE8)
            } else {
                rgba(0xF8FAFCF0)
            })
            .border_1()
            .border_color(glass_border)
            .rounded(px(cur_radius))
            .px(px(14.0))
            .py(px(10.0))
            .gap(px(8.0))
            .overflow_hidden()
            .cursor_grab()
            .on_hover(on_hover)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                entity_drag.update(cx, |view, _| view.begin_drag(false));
            })
            // Subtle top specular glass reflection
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(18.0))
                    .right(px(18.0))
                    .h(px(1.0))
                    .bg(with_alpha(top_sheen, expanded_alpha)),
            )
            // Top bar
            .child(
                div()
                    .mt(px(top_glide_y))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(9.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("widget-rec-btn")
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(30.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .cursor_pointer()
                                    .bg(with_alpha(
                                        if is_rec { t.danger } else { t.accent },
                                        expanded_alpha,
                                    ))
                                    .hover(|s| {
                                        s.bg(if is_rec {
                                            t.danger_hover
                                        } else {
                                            t.accent_hover
                                        })
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, _| {
                                        ctrl_toggle.toggle_recording();
                                    })
                                    .child(if is_rec {
                                        div()
                                            .size(px(10.0))
                                            .rounded(px(2.0))
                                            .bg(with_alpha(gpui::white(), expanded_alpha))
                                            .into_any_element()
                                    } else {
                                        div()
                                            .size(px(10.0))
                                            .rounded_full()
                                            .bg(with_alpha(gpui::white(), expanded_alpha))
                                            .into_any_element()
                                    }),
                            )
                            .when(is_rec, |el| {
                                el.child(
                                    div()
                                        .id("widget-cancel-btn")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .px(px(9.0))
                                        .h(px(26.0))
                                        .flex_shrink_0()
                                        .rounded(px(7.0))
                                        .cursor_pointer()
                                        .bg(btn_bg)
                                        .border_1()
                                        .border_color(with_alpha(glass_border, expanded_alpha))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(stable_color)
                                        .child("Cancel")
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(move |_, _, _| {
                                            ctrl_cancel.cancel_recording();
                                        }),
                                )
                            })
                            .child(render_liquid_wave(
                                self.smooth_level,
                                is_rec,
                                self.wave_phase,
                                with_alpha(wave_primary, expanded_alpha),
                                with_alpha(wave_edge, expanded_alpha),
                                false,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(status_color)
                                            .truncate()
                                            .child(status_text),
                                    )
                                    .child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.5))
                                            .flex_shrink_0()
                                            .rounded(px(4.0))
                                            .bg(with_alpha(t.accent_soft, expanded_alpha))
                                            .text_color(with_alpha(t.accent, expanded_alpha))
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::BOLD)
                                            .child(lang_badge),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("widget-copy-btn")
                                    .px(px(9.0))
                                    .h(px(26.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(7.0))
                                    .cursor_pointer()
                                    .bg(btn_bg)
                                    .hover(|s| {
                                        s.bg(if t.is_dark {
                                            rgba(0xFFFFFF2E)
                                        } else {
                                            rgba(0x0F172A20)
                                        })
                                    })
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(with_alpha(
                                        if has_latest {
                                            t.text_primary
                                        } else {
                                            t.text_muted
                                        },
                                        expanded_alpha,
                                    ))
                                    .child("Copy")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, _| {
                                        ctrl_copy.copy_last_transcription();
                                    }),
                            )
                            .child(
                                div()
                                    .id("widget-open-btn")
                                    .px(px(9.0))
                                    .h(px(26.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(7.0))
                                    .cursor_pointer()
                                    .bg(btn_bg)
                                    .hover(|s| {
                                        s.bg(if t.is_dark {
                                            rgba(0xFFFFFF2E)
                                        } else {
                                            rgba(0x0F172A20)
                                        })
                                    })
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(stable_color)
                                    .child("Open")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, _| {
                                        ctrl_open.show_main_window();
                                    }),
                            )
                            .child(
                                div()
                                    .id("widget-hide-btn")
                                    .size(px(26.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(7.0))
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(if t.is_dark {
                                            rgba(0xFFFFFF24)
                                        } else {
                                            rgba(0x0F172A18)
                                        })
                                    })
                                    .text_xs()
                                    .text_color(with_alpha(t.text_secondary, expanded_alpha))
                                    .child("×")
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(move |_, _, _| {
                                        ctrl_hide.toggle_widget_visibility();
                                    }),
                            ),
                    ),
            )
            // Preview strip
            .child(
                div()
                    .mt(px(preview_glide_y))
                    .w_full()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .px(px(11.0))
                    .py(px(6.0))
                    .rounded(px(9.0))
                    .bg(with_alpha(
                        if t.is_dark {
                            rgba(0x020617B4).into()
                        } else {
                            rgba(0xFFFFFFCC).into()
                        },
                        expanded_alpha,
                    ))
                    .border_1()
                    .border_color(with_alpha(
                        if t.is_dark {
                            rgba(0xFFFFFF1E).into()
                        } else {
                            rgba(0x0F172A18).into()
                        },
                        expanded_alpha,
                    ))
                    .overflow_hidden()
                    .when(display_is_rtl, |el| el.justify_end())
                    .child(if is_live_text {
                        if display_is_rtl {
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_end()
                                .min_w_0()
                                .overflow_hidden()
                                .when(is_rec, |el| {
                                    el.child(
                                        div()
                                            .mr(px(5.0))
                                            .w(px(2.0))
                                            .h(px(13.0))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(with_alpha(
                                                t.accent,
                                                expanded_alpha * (0.20 + 0.80 * dot_pulse),
                                            )),
                                    )
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(stable_color)
                                        .truncate()
                                        .child(SharedString::from(tail_window(&live_full, 62))),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .min_w_0()
                                .overflow_hidden()
                                .when(!prefix_display.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(stable_color)
                                            .truncate()
                                            .child(SharedString::from(prefix_display)),
                                    )
                                })
                                .when(!fresh_display.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(if word_ease < 0.85 { 3.0 } else { 0.0 }))
                                            .rounded(px(4.0))
                                            .bg(with_alpha(
                                                t.accent_soft,
                                                expanded_alpha * (1.0 - word_ease) * 0.95,
                                            ))
                                            .text_xs()
                                            .text_color(fresh_color)
                                            .child(SharedString::from(fresh_display)),
                                    )
                                })
                                .when(is_rec, |el| {
                                    el.child(
                                        div()
                                            .ml(px(4.0))
                                            .w(px(2.0))
                                            .h(px(13.0))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(with_alpha(
                                                t.accent,
                                                expanded_alpha * (0.20 + 0.80 * dot_pulse),
                                            )),
                                    )
                                })
                                .into_any_element()
                        }
                    } else {
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(with_alpha(
                                if has_content {
                                    t.text_primary
                                } else {
                                    t.text_muted
                                },
                                expanded_alpha,
                            ))
                            .truncate()
                            .child(SharedString::from(fallback_text))
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }
}

fn rgb_hsla(hex: u32) -> Hsla {
    gpui::rgb(hex).into()
}
