use anyhow::{Context, Result, anyhow};
use global_hotkey::hotkey::{Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use tracing::{error, info, warn};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog,
    IFileOpenDialog, IFileSaveDialog, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, SIGDN_FILESYSPATH, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DispatchMessageW, GWL_EXSTYLE, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, HICON, HWND_TOPMOST, ICONINFO, MF_SEPARATOR, MF_STRING,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_RESTORE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::core::{HSTRING, PCWSTR, w};

const WM_TRAY_CALLBACK: u32 = WM_APP + 10;
const WM_PLATFORM_CMD: u32 = WM_APP + 11;
const TRAY_ICON_ID: u32 = 1;

const MENU_OPEN: usize = 1001;
const MENU_TOGGLE_RECORD: usize = 1002;
const MENU_CANCEL_RECORD: usize = 1003;
const MENU_COPY_LAST: usize = 1004;
const MENU_TOGGLE_WIDGET: usize = 1005;
const MENU_QUIT: usize = 1006;

const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "VoiceFlow";

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    HotkeyRecordPressed,
    HotkeyRecordReleased,
    HotkeyCancelPressed,
    HotkeyCopyLastPressed,
    TrayOpenMain,
    TrayToggleRecord,
    TrayCancelRecord,
    TrayCopyLast,
    TrayToggleWidget,
    TrayQuit,
    HotkeyError(String),
}

enum PlatformThreadCmd {
    UpdateHotkeys {
        record: String,
        copy_last: String,
        escape_cancel: bool,
    },
    SetEscapeActive(bool),
    SetTrayState {
        recording: bool,
        tooltip: String,
    },
    Shutdown,
}

static TRAY_EVENT_TX: parking_lot::Mutex<Option<Sender<PlatformEvent>>> =
    parking_lot::Mutex::new(None);
static TRAY_STATE: parking_lot::Mutex<(bool, bool)> = parking_lot::Mutex::new((false, true));

pub struct PlatformBridge {
    cmd_tx: Sender<PlatformThreadCmd>,
    tray_hwnd: parking_lot::Mutex<isize>,
    thread: Option<thread::JoinHandle<()>>,
}

impl PlatformBridge {
    /// Spawns a lightweight dedicated Win32 message-loop thread hosting both `global-hotkey`
    /// and the native `Shell_NotifyIconW` system tray icon.
    pub fn start(
        record_hotkey: String,
        copy_last_hotkey: String,
        escape_cancel: bool,
    ) -> (Self, Receiver<PlatformEvent>) {
        let (event_tx, event_rx) = mpsc::channel::<PlatformEvent>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<PlatformThreadCmd>();
        let (hwnd_tx, hwnd_rx) = mpsc::channel::<isize>();

        *TRAY_EVENT_TX.lock() = Some(event_tx.clone());

        let cmd_tx_clone = cmd_tx.clone();
        let thread = thread::Builder::new()
            .name("voiceflow-win32".to_string())
            .spawn(move || {
                run_win32_thread(
                    record_hotkey,
                    copy_last_hotkey,
                    escape_cancel,
                    event_tx,
                    cmd_rx,
                    hwnd_tx,
                );
                let _ = cmd_tx_clone;
            })
            .expect("failed to spawn win32 integration thread");

        let hwnd = hwnd_rx.recv().unwrap_or(0);
        (
            Self {
                cmd_tx,
                tray_hwnd: parking_lot::Mutex::new(hwnd),
                thread: Some(thread),
            },
            event_rx,
        )
    }

    fn wake(&self) {
        let h = *self.tray_hwnd.lock();
        if h != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(h as *mut std::ffi::c_void)),
                    WM_PLATFORM_CMD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn update_hotkeys(&self, record: &str, copy_last: &str, escape_cancel: bool) {
        let _ = self.cmd_tx.send(PlatformThreadCmd::UpdateHotkeys {
            record: record.to_string(),
            copy_last: copy_last.to_string(),
            escape_cancel,
        });
        self.wake();
    }

    pub fn set_escape_active(&self, active: bool) {
        let _ = self.cmd_tx.send(PlatformThreadCmd::SetEscapeActive(active));
        self.wake();
    }

    pub fn set_tray_state(&self, recording: bool, widget_visible: bool, tooltip: &str) {
        *TRAY_STATE.lock() = (recording, widget_visible);
        let _ = self.cmd_tx.send(PlatformThreadCmd::SetTrayState {
            recording,
            tooltip: tooltip.to_string(),
        });
        self.wake();
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(PlatformThreadCmd::Shutdown);
        self.wake();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        *TRAY_EVENT_TX.lock() = None;
    }
}

impl Drop for PlatformBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct HotkeyStateBundle {
    manager: GlobalHotKeyManager,
    record_hk: Option<HotKey>,
    copy_hk: Option<HotKey>,
    escape_hk: Option<HotKey>,
    escape_enabled: bool,
    escape_registered: bool,
}

impl HotkeyStateBundle {
    fn new(record: &str, copy_last: &str, escape_enabled: bool, event_tx: &Sender<PlatformEvent>) -> Result<Self> {
        let manager = GlobalHotKeyManager::new()
            .map_err(|e| anyhow!("Failed to initialize GlobalHotKeyManager: {e}"))?;
        let mut bundle = Self {
            manager,
            record_hk: None,
            copy_hk: None,
            escape_hk: Some(HotKey::new(None, Code::Escape)),
            escape_enabled,
            escape_registered: false,
        };
        bundle.rebind(record, copy_last, escape_enabled, event_tx);
        Ok(bundle)
    }

    fn rebind(&mut self, record: &str, copy_last: &str, escape_enabled: bool, event_tx: &Sender<PlatformEvent>) {
        if let Some(hk) = self.record_hk.take() {
            let _ = self.manager.unregister(hk);
        }
        if let Some(hk) = self.copy_hk.take() {
            let _ = self.manager.unregister(hk);
        }
        self.escape_enabled = escape_enabled;

        if !record.trim().is_empty() {
            match parse_hotkey(record) {
                Ok(hk) => match self.manager.register(hk) {
                    Ok(()) => {
                        info!("Registered record hotkey: {record}");
                        self.record_hk = Some(hk);
                    }
                    Err(e) => {
                        let msg = format!("Could not register hotkey '{record}': {e}");
                        warn!("{msg}");
                        let _ = event_tx.send(PlatformEvent::HotkeyError(msg));
                    }
                },
                Err(e) => {
                    let msg = format!("Invalid hotkey '{record}': {e}");
                    warn!("{msg}");
                    let _ = event_tx.send(PlatformEvent::HotkeyError(msg));
                }
            }
        }

        if !copy_last.trim().is_empty() {
            match parse_hotkey(copy_last) {
                Ok(hk) => match self.manager.register(hk) {
                    Ok(()) => {
                        info!("Registered copy-last hotkey: {copy_last}");
                        self.copy_hk = Some(hk);
                    }
                    Err(e) => {
                        warn!("Could not register copy-last hotkey '{copy_last}': {e}");
                    }
                },
                Err(e) => {
                    warn!("Invalid copy-last hotkey '{copy_last}': {e}");
                }
            }
        }
    }

    fn set_escape_active(&mut self, active: bool) {
        let should_register = active && self.escape_enabled;
        if should_register && !self.escape_registered {
            if let Some(hk) = self.escape_hk {
                if self.manager.register(hk).is_ok() {
                    self.escape_registered = true;
                }
            }
        } else if !should_register && self.escape_registered {
            if let Some(hk) = self.escape_hk {
                let _ = self.manager.unregister(hk);
                self.escape_registered = false;
            }
        }
    }
}

pub fn parse_hotkey(spec: &str) -> Result<HotKey> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Hotkey string is empty"));
    }
    HotKey::from_str(trimmed).map_err(|e| anyhow!("{e}"))
}

fn run_win32_thread(
    record_hotkey: String,
    copy_last_hotkey: String,
    escape_cancel: bool,
    event_tx: Sender<PlatformEvent>,
    cmd_rx: Receiver<PlatformThreadCmd>,
    hwnd_tx: Sender<isize>,
) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("VoiceFlowTrayWindowClass");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("VoiceFlow Tray"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .unwrap_or_default();

        let _ = hwnd_tx.send(hwnd.0 as isize);

        // Create crisp idle & recording tray icons procedurally (no external .ico dependency).
        let icon_idle = create_circle_mic_icon(0x14, 0xB8, 0xA6); // teal
        let icon_rec = create_circle_mic_icon(0xEF, 0x44, 0x44); // red

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: icon_idle,
            ..Default::default()
        };
        write_tooltip(&mut nid.szTip, "VoiceFlow — Ready");
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        // Initialize global hotkeys on the SAME message-pump thread so WM_HOTKEY and WM_TIMER work.
        let mut hk_bundle = match HotkeyStateBundle::new(
            &record_hotkey,
            &copy_last_hotkey,
            escape_cancel,
            &event_tx,
        ) {
            Ok(b) => Some(b),
            Err(e) => {
                error!("{e}");
                let _ = event_tx.send(PlatformEvent::HotkeyError(e.to_string()));
                None
            }
        };

        // Forward global-hotkey events on a tiny listener thread.
        let record_id = hk_bundle
            .as_ref()
            .and_then(|b| b.record_hk.map(|h| h.id()));
        let copy_id = hk_bundle
            .as_ref()
            .and_then(|b| b.copy_hk.map(|h| h.id()));
        let esc_id = hk_bundle
            .as_ref()
            .and_then(|b| b.escape_hk.map(|h| h.id()));

        let ids = std::sync::Arc::new(parking_lot::Mutex::new((record_id, copy_id, esc_id)));
        let ids_listener = ids.clone();
        let tx_listener = event_tx.clone();
        thread::Builder::new()
            .name("voiceflow-hotkey-rx".to_string())
            .spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(ev) = receiver.recv() {
                    let (rec, copy, esc) = *ids_listener.lock();
                    if Some(ev.id) == rec {
                        let _ = match ev.state {
                            HotKeyState::Pressed => {
                                tx_listener.send(PlatformEvent::HotkeyRecordPressed)
                            }
                            HotKeyState::Released => {
                                tx_listener.send(PlatformEvent::HotkeyRecordReleased)
                            }
                        };
                    } else if Some(ev.id) == esc && ev.state == HotKeyState::Pressed {
                        let _ = tx_listener.send(PlatformEvent::HotkeyCancelPressed);
                    } else if Some(ev.id) == copy && ev.state == HotKeyState::Pressed {
                        let _ = tx_listener.send(PlatformEvent::HotkeyCopyLastPressed);
                    }
                }
            })
            .ok();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_PLATFORM_CMD {
                let mut should_quit = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        PlatformThreadCmd::UpdateHotkeys {
                            record,
                            copy_last,
                            escape_cancel,
                        } => {
                            if let Some(b) = hk_bundle.as_mut() {
                                b.rebind(&record, &copy_last, escape_cancel, &event_tx);
                                *ids.lock() = (
                                    b.record_hk.map(|h| h.id()),
                                    b.copy_hk.map(|h| h.id()),
                                    b.escape_hk.map(|h| h.id()),
                                );
                            }
                        }
                        PlatformThreadCmd::SetEscapeActive(active) => {
                            if let Some(b) = hk_bundle.as_mut() {
                                b.set_escape_active(active);
                            }
                        }
                        PlatformThreadCmd::SetTrayState {
                            recording,
                            tooltip,
                        } => {
                            nid.hIcon = if recording { icon_rec } else { icon_idle };
                            write_tooltip(&mut nid.szTip, &tooltip);
                            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                        }
                        PlatformThreadCmd::Shutdown => {
                            should_quit = true;
                        }
                    }
                }
                if should_quit {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                    if let Some(b) = hk_bundle.as_mut() {
                        b.set_escape_active(false);
                    }
                    drop(hk_bundle.take());
                    let _ = DestroyIcon(icon_idle);
                    let _ = DestroyIcon(icon_rec);
                    PostQuitMessage(0);
                    break;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_TRAY_CALLBACK => {
                let mouse_msg = lparam.0 as u32;
                if mouse_msg == WM_LBUTTONDBLCLK {
                    if let Some(tx) = TRAY_EVENT_TX.lock().as_ref() {
                        let _ = tx.send(PlatformEvent::TrayOpenMain);
                    }
                } else if mouse_msg == WM_RBUTTONUP {
                    show_tray_menu(hwnd);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let cmd_id = (wparam.0 & 0xFFFF) as usize;
                let ev = match cmd_id {
                    MENU_OPEN => Some(PlatformEvent::TrayOpenMain),
                    MENU_TOGGLE_RECORD => Some(PlatformEvent::TrayToggleRecord),
                    MENU_CANCEL_RECORD => Some(PlatformEvent::TrayCancelRecord),
                    MENU_COPY_LAST => Some(PlatformEvent::TrayCopyLast),
                    MENU_TOGGLE_WIDGET => Some(PlatformEvent::TrayToggleWidget),
                    MENU_QUIT => Some(PlatformEvent::TrayQuit),
                    _ => None,
                };
                if let (Some(e), Some(tx)) = (ev, TRAY_EVENT_TX.lock().as_ref()) {
                    let _ = tx.send(e);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe fn show_tray_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let (recording, widget_visible) = *TRAY_STATE.lock();

        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open VoiceFlow"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let rec_label = if recording {
            w!("Stop Recording")
        } else {
            w!("Start Recording")
        };
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_RECORD, rec_label);
        if recording {
            let _ = AppendMenuW(menu, MF_STRING, MENU_CANCEL_RECORD, w!("Cancel Recording"));
        }
        let _ = AppendMenuW(menu, MF_STRING, MENU_COPY_LAST, w!("Copy Last Transcription"));
        let widget_label = if widget_visible {
            w!("Hide Floating Widget")
        } else {
            w!("Show Floating Widget")
        };
        let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_WIDGET, widget_label);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit VoiceFlow"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

fn write_tooltip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (i, u) in text.encode_utf16().take(127).enumerate() {
        dst[i] = u;
    }
}

unsafe fn create_circle_mic_icon(r: u8, g: u8, b: u8) -> HICON {
    unsafe {
        let size: i32 = 32;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbm_color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return HICON::default();
        };

        if !bits.is_null() {
            let pixels =
                std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
            let cx = 15.5_f32;
            let cy = 15.5_f32;
            for y in 0..size {
                for x in 0..size {
                    let dx = x as f32 - cx;
                    let dy = y as f32 - cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let idx = (y * size + x) as usize;

                    if dist <= 14.5 {
                        // Draw a clean white microphone silhouette inside the colored badge.
                        let in_capsule = dx.abs() <= 3.2 && dy >= -8.0 && dy <= 0.5
                            || (dx * dx + (dy + 5.2) * (dy + 5.2) <= 3.2 * 3.2)
                            || (dx * dx + (dy - 0.5) * (dy - 0.5) <= 3.2 * 3.2);
                        let arc_d = (dx * dx + (dy - 0.5) * (dy - 0.5)).sqrt();
                        let in_u = dy >= -0.5 && arc_d >= 5.0 && arc_d <= 6.8;
                        let in_stem = dx.abs() <= 1.0 && dy >= 6.5 && dy <= 10.5;
                        let in_base = dx.abs() <= 4.5 && dy >= 9.5 && dy <= 11.2;

                        if in_capsule || in_u || in_stem || in_base {
                            pixels[idx] = 0xFF_FF_FF_FF;
                        } else {
                            let alpha = if dist > 13.5 {
                                ((14.5 - dist).clamp(0.0, 1.0) * 255.0) as u32
                            } else {
                                255
                            };
                            pixels[idx] =
                                (alpha << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                        }
                    } else {
                        pixels[idx] = 0x00_00_00_00;
                    }
                }
            }
        }

        let mask_bytes = vec![0u8; ((size * size) / 8) as usize];
        let hbm_mask = CreateBitmap(size, size, 1, 1, Some(mask_bytes.as_ptr() as _));
        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&ii).unwrap_or_default();
        let _ = DeleteObject(hbm_color.into());
        let _ = DeleteObject(hbm_mask.into());
        icon
    }
}

/// Ensures only one instance of VoiceFlow runs at a time.
pub fn acquire_single_instance() -> Option<HANDLE> {
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\VoiceFlowSingleInstanceMutex")).ok()?;
        let err = windows::Win32::Foundation::GetLastError();
        if err == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        Some(handle)
    }
}

/// Configures a GPUI floating widget HWND as always-on-top, tool-window (no taskbar button),
/// non-activating (clicking never steals focus from the user's active text field), and applies
/// native Windows 11 rounded corners + dark/light mode hint. Backdrop blur is handled natively
/// by GPUI's `WindowBackgroundAppearance::Blurred`.
pub fn configure_floating_widget_hwnd(raw_hwnd: isize, is_dark: bool) {
    if raw_hwnd == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let new_ex = ex | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex.0 as isize);

        let dark_val: i32 = if is_dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Returns the default top-center anchor `(center_x, top_y)` in physical screen pixels.
pub fn default_widget_anchor(scale_factor: f32) -> (i32, i32) {
    unsafe {
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(800);
        let top_margin = (12.0 * scale_factor).round() as i32;
        (screen_w / 2, top_margin)
    }
}

/// Returns the current cursor position `(x, y)` in physical screen pixels.
pub fn get_cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// Returns true if the primary (left) mouse button is currently physically held down.
pub fn is_left_mouse_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

/// Positions the floating widget centered horizontally around `center_x` at `top_y`,
/// clamped cleanly within the full virtual desktop (supports multi-monitor setups!).
/// Returns the actual applied `(x, y)` top-left physical coordinates.
pub fn position_widget_around_anchor(
    raw_hwnd: isize,
    center_x: i32,
    top_y: i32,
    logical_width: f32,
    logical_height: f32,
    scale_factor: f32,
    keep_size: bool,
) -> (i32, i32) {
    if raw_hwnd == 0 {
        return (0, 0);
    }
    unsafe {
        let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(800);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(600);

        let w = (logical_width * scale_factor).round() as i32;
        let h = (logical_height * scale_factor).round() as i32;
        let pad = (6.0 * scale_factor).round() as i32;

        let min_x = vx + pad;
        let max_x = (vx + vw - w - pad).max(min_x);
        let min_y = vy + pad;
        let max_y = (vy + vh - h - pad).max(min_y);

        let x = (center_x - w / 2).clamp(min_x, max_x);
        let y = top_y.clamp(min_y, max_y);

        let flags = if keep_size {
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER
        } else {
            SWP_NOACTIVATE | SWP_NOZORDER
        };
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, flags);
        (x, y)
    }
}

pub fn set_window_visible(raw_hwnd: isize, visible: bool, activate: bool) {
    if raw_hwnd == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);
        if visible {
            let _ = ShowWindow(hwnd, if activate { SW_RESTORE } else { SW_SHOW });
            if activate {
                let _ = SetForegroundWindow(hwnd);
            }
        } else {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Enables or disables Launch at Windows Startup in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_launch_at_startup(enabled: bool) -> Result<()> {
    let exe_path = std::env::current_exe().context("Cannot determine executable path")?;
    let value = format!("\"{}\" --minimized", exe_path.display());

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY_PATH),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Err(anyhow!("Failed to open Windows Run registry key: {status:?}"));
        }
        let result = if enabled {
            let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let st = RegSetValueExW(
                hkey,
                &HSTRING::from(RUN_VALUE_NAME),
                Some(0),
                REG_SZ,
                Some(bytes),
            );
            if st.is_err() {
                Err(anyhow!("Failed to write startup registry value: {st:?}"))
            } else {
                info!("Enabled launch at Windows startup");
                Ok(())
            }
        } else {
            let _ = RegDeleteValueW(hkey, &HSTRING::from(RUN_VALUE_NAME));
            info!("Disabled launch at Windows startup");
            Ok(())
        };
        let _ = RegCloseKey(hkey);
        result
    }
}

/// Opens a native Windows folder selection dialog (`IFileOpenDialog` with `FOS_PICKFOLDERS`).
pub fn pick_folder_dialog(title: &str) -> Option<std::path::PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Option<std::path::PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
                .ok()?;
            dialog.SetTitle(&HSTRING::from(title)).ok()?;
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = pwstr.to_string().ok()?;
            CoTaskMemFree(Some(pwstr.as_ptr() as _));
            Some(std::path::PathBuf::from(path_str))
        })();
        CoUninitialize();
        result
    }
}

/// Opens a native Windows Save File dialog for exporting WAV audio files.
pub fn save_wav_dialog(default_filename: &str) -> Option<std::path::PathBuf> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Option<std::path::PathBuf> {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)
                .ok()?;
            dialog.SetTitle(w!("Export Audio Recording")).ok()?;
            dialog.SetDefaultExtension(w!("wav")).ok()?;
            dialog.SetFileName(&HSTRING::from(default_filename)).ok()?;
            let filters = [COMDLG_FILTERSPEC {
                pszName: w!("WAV Audio (*.wav)"),
                pszSpec: w!("*.wav"),
            }];
            dialog.SetFileTypes(&filters).ok()?;
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = pwstr.to_string().ok()?;
            CoTaskMemFree(Some(pwstr.as_ptr() as _));
            Some(std::path::PathBuf::from(path_str))
        })();
        CoUninitialize();
        result
    }
}

/// Opens a folder in Windows Explorer.
pub fn open_folder_in_explorer(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = Command::new("explorer.exe").arg(dir).spawn();
}

/// Opens Windows Explorer with the specific file selected.
pub fn reveal_file_in_explorer(path: &Path) {
    if path.is_file() {
        let _ = Command::new("explorer.exe")
            .arg(format!("/select,{}", path.display()))
            .spawn();
    } else if let Some(parent) = path.parent() {
        open_folder_in_explorer(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_hotkeys() {
        assert!(parse_hotkey("Ctrl+Shift+Space").is_ok());
        assert!(parse_hotkey("Alt+Space").is_ok());
        assert!(parse_hotkey("F9").is_ok());
        assert!(parse_hotkey("").is_err());
        assert!(parse_hotkey("NotARealKeyCombo+++").is_err());
    }
}
