#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asr_engine;
mod audio;
mod config;
mod controller;
mod history;
mod model_manager;
mod text_output;
mod ui;
mod windows_integration;

use config::Config;
use controller::{AppController, WindowAction, apply_window_visibility};
use gpui::{
    App, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, point, prelude::*, px, size,
};
use gpui_platform::application;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;
use tracing::{info, warn};
use ui::floating_widget::FloatingWidgetView;
use ui::main_window::MainWindowView;
use windows_integration::acquire_single_instance;

fn init_logging(cfg: &Config) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("voiceflow=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
    info!(
        "VoiceFlow starting (data_dir={}, model_dir={})",
        cfg.data_dir.display(),
        cfg.model_dir.display()
    );
}

fn main() {
    let _instance_guard = match acquire_single_instance() {
        Some(h) => h,
        None => {
            // Another instance is already running.
            return;
        }
    };

    let mut cfg = Config::load();
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--minimized") {
        cfg.start_minimized = true;
    }

    init_logging(&cfg);

    let (controller, platform_rx) = AppController::new(cfg.clone());
    let controller = Arc::new(controller);
    let (win_tx, win_rx) = mpsc::channel::<WindowAction>();
    controller.set_window_action_tx(win_tx);

    // Bridge Win32 tray + global-hotkey events into the controller.
    let ctrl_events = controller.clone();
    std::thread::Builder::new()
        .name("voiceflow-events".to_string())
        .spawn(move || {
            while let Ok(ev) = platform_rx.recv() {
                ctrl_events.handle_platform_event(ev);
            }
        })
        .ok();

    let ctrl_app = controller.clone();
    application().run(move |cx: &mut App| {
        let initial_snap = ctrl_app.snapshot();

        // 1. Open Main Application Window
        let main_bounds = Bounds::centered(None, size(px(980.0), px(680.0)), cx);
        let main_ctrl = ctrl_app.clone();
        let main_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(main_bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("VoiceFlow".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                focus: initial_snap.main_visible,
                show: initial_snap.main_visible,
                kind: WindowKind::Normal,
                is_movable: true,
                is_resizable: true,
                is_minimizable: true,
                window_background: WindowBackgroundAppearance::Opaque,
                app_id: Some("VoiceFlow".to_string()),
                window_min_size: Some(size(px(760.0), px(540.0))),
                app_owns_titlebar_drag: false,
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                display_id: None,
                window_decorations: None,
                icon: None,
                tabbing_identifier: None,
                use_display_p3: false,
            },
            move |window, cx| {
                let c_close = main_ctrl.clone();
                window.on_window_should_close(cx, move |window, _cx| {
                    let minimize = c_close.snapshot().config.minimize_to_tray_on_close;
                    if minimize {
                        let hwnd = extract_hwnd(window);
                        apply_window_visibility(hwnd, false, false);
                        c_close.set_main_visible(false);
                        false
                    } else {
                        c_close.quit();
                        true
                    }
                });
                cx.new(|cx| MainWindowView::new(main_ctrl.clone(), window, cx))
            },
        );

        // 2. Open Floating Liquid-Glass Dynamic Island at center-top of screen
        let widget_bounds = Bounds::new(
            point(px(0.0), px(12.0)),
            size(
                px(ui::floating_widget::COLLAPSED_W),
                px(ui::floating_widget::COLLAPSED_H),
            ),
        );
        let widget_ctrl = ctrl_app.clone();
        let widget_task = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(widget_bounds)),
                titlebar: None,
                focus: false,
                show: initial_snap.widget_visible,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Blurred,
                app_id: Some("VoiceFlowWidget".to_string()),
                window_min_size: None,
                app_owns_titlebar_drag: false,
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                display_id: None,
                window_decorations: None,
                icon: None,
                tabbing_identifier: None,
                use_display_p3: false,
            },
            move |window, cx| {
                cx.new(|cx| FloatingWidgetView::new(widget_ctrl.clone(), window, cx))
            },
        );

        // 3. Await window handles and process WindowAction messages from tray/hotkey/controller.
        let ctrl_actions = ctrl_app.clone();
        cx.spawn(async move |cx| {
            let main_handle = match main_task.await {
                Ok(h) => Some(h),
                Err(e) => {
                    warn!("Failed to open main window: {e}");
                    None
                }
            };
            let widget_handle = match widget_task.await {
                Ok(h) => Some(h),
                Err(e) => {
                    warn!("Failed to open floating widget window: {e}");
                    None
                }
            };

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(60))
                    .await;
                while let Ok(action) = win_rx.try_recv() {
                    match action {
                        WindowAction::ShowMain => {
                            if let Some(h) = main_handle {
                                let _ = h.update(cx, |view, window, cx| {
                                    apply_window_visibility(view.hwnd, true, true);
                                    window.activate_window();
                                    cx.notify();
                                });
                            }
                            ctrl_actions.set_main_visible(true);
                        }
                        WindowAction::ShowWidget => {
                            if let Some(h) = widget_handle {
                                let is_dark = ctrl_actions.snapshot().config.theme
                                    == config::AppTheme::Dark;
                                let _ = h.update(cx, |view, window, cx| {
                                    windows_integration::configure_floating_widget_hwnd(
                                        view.hwnd, is_dark,
                                    );
                                    view.sync_position_from_anchor(window);
                                    apply_window_visibility(view.hwnd, true, false);
                                    cx.notify();
                                });
                            }
                            ctrl_actions.set_widget_visible_flag(true);
                        }
                        WindowAction::ResetWidgetPosition => {
                            if let Some(h) = widget_handle {
                                let _ = h.update(cx, |view, window, cx| {
                                    view.reset_to_top_center(window);
                                    cx.notify();
                                });
                            }
                        }
                        WindowAction::HideWidget => {
                            if let Some(h) = widget_handle {
                                let _ = h.update(cx, |view, _window, _cx| {
                                    apply_window_visibility(view.hwnd, false, false);
                                });
                            }
                            ctrl_actions.set_widget_visible_flag(false);
                        }
                        WindowAction::Quit => {
                            let _ = cx.update(|cx| cx.quit());
                            return;
                        }
                    }
                }
            }
        })
        .detach();
    });
}

fn extract_hwnd(window: &gpui::Window) -> isize {
    match HasWindowHandle::window_handle(window) {
        Ok(handle) => match handle.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get(),
            _ => 0,
        },
        Err(_) => 0,
    }
}
