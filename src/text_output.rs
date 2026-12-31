use crate::config::InsertMethod;
use anyhow::{Context, Result, anyhow};
use arboard::Clipboard;
use std::time::Duration;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, SetForegroundWindow};

/// Captures the currently focused foreground window so we can restore focus before inserting text
/// (e.g., if the user clicked the floating widget's Stop button).
pub fn capture_foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Copies UTF-8 text (Persian, English, or mixed) to the native Windows clipboard.
pub fn copy_to_clipboard(text: &str) -> Result<()> {
    let mut clipboard = Clipboard::new().context("Failed to access Windows clipboard")?;
    clipboard
        .set_text(text.to_string())
        .context("Failed to write text to clipboard")?;
    Ok(())
}

/// Inserts text into the target window (or current foreground window if `target_hwnd` is 0 or
/// matches our own process).
pub fn insert_text(
    text: &str,
    target_hwnd: isize,
    method: InsertMethod,
    restore_clipboard: bool,
    keep_in_clipboard: bool,
) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }

    // Restore focus to the window the user was dictating into, if it still exists.
    if target_hwnd != 0 {
        let hwnd = HWND(target_hwnd as *mut std::ffi::c_void);
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let current = GetForegroundWindow();
                if current != hwnd {
                    let _ = SetForegroundWindow(hwnd);
                    std::thread::sleep(Duration::from_millis(60));
                }
            }
        }
    }

    match method {
        InsertMethod::UnicodeInput => {
            if let Err(e) = send_unicode_string(text) {
                warn!("SendInput unicode failed ({e}); falling back to clipboard paste");
                send_clipboard_paste(text, restore_clipboard && !keep_in_clipboard)?;
            }
        }
        InsertMethod::ClipboardPaste => {
            send_clipboard_paste(text, restore_clipboard && !keep_in_clipboard)?;
        }
    }

    Ok(())
}

/// Sends arbitrary UTF-16 text (including Persian characters, ZWNJ `U+200C`, emoji, and English)
/// directly into the focused control using `SendInput` with `KEYEVENTF_UNICODE`.
fn send_unicode_string(text: &str) -> Result<()> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.is_empty() {
        return Ok(());
    }

    // Chunk to keep Windows input queue responsive for long dictations.
    const CHUNK_UNITS: usize = 64;
    let input_size = std::mem::size_of::<INPUT>() as i32;

    for chunk in units.chunks(CHUNK_UNITS) {
        let mut inputs = Vec::with_capacity(chunk.len() * 2);
        for &code_unit in chunk {
            // Convert LF/CR cleanly into VK_RETURN if needed; otherwise send literal Unicode unit.
            if code_unit == b'\n' as u16 {
                inputs.push(vk_input(VIRTUAL_KEY(0x0D), false));
                inputs.push(vk_input(VIRTUAL_KEY(0x0D), true));
                continue;
            }
            if code_unit == b'\r' as u16 {
                continue;
            }
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: code_unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }

        if inputs.is_empty() {
            continue;
        }
        let sent = unsafe { SendInput(&inputs, input_size) };
        if sent == 0 {
            return Err(anyhow!(
                "SendInput returned 0 (target window may be elevated or blocking synthetic input)"
            ));
        }
        debug!("Inserted {} input events ({} sent)", inputs.len(), sent);
        if units.len() > CHUNK_UNITS {
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    info!("Inserted {} UTF-16 code units via SendInput", units.len());
    Ok(())
}

/// Computes the text to **append** without ever deleting or rewriting already-typed text.
/// Returns `None` when there is nothing new to type.
pub fn compute_append_delta(already_typed: &str, latest_text: &str) -> Option<String> {
    if latest_text.is_empty() || latest_text == already_typed {
        return None;
    }
    if already_typed.is_empty() {
        return Some(latest_text.to_string());
    }
    if let Some(suffix) = latest_text.strip_prefix(already_typed) {
        return if suffix.is_empty() {
            None
        } else {
            Some(suffix.to_string())
        };
    }

    // If a rare revision altered punctuation/spacing earlier in the committed buffer,
    // never delete/rewrite the user's document — only append genuinely new trailing words.
    let typed_words = already_typed.split_whitespace().count();
    let latest_words: Vec<&str> = latest_text.split_whitespace().collect();
    if latest_words.len() <= typed_words {
        return None;
    }
    let tail = latest_words[typed_words..].join(" ");
    if tail.is_empty() {
        return None;
    }
    if already_typed.ends_with(char::is_whitespace) {
        Some(tail)
    } else {
        Some(format!(" {tail}"))
    }
}

/// Appends finalized text directly into the currently focused control via Unicode `SendInput`
/// without moving the cursor backwards or deleting existing text.
pub fn append_text(delta: &str) -> Result<()> {
    if delta.is_empty() {
        return Ok(());
    }
    send_unicode_string(delta)
}

fn vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_clipboard_paste(text: &str, restore_previous: bool) -> Result<()> {
    let previous = if restore_previous {
        Clipboard::new().ok().and_then(|mut c| c.get_text().ok())
    } else {
        None
    };

    copy_to_clipboard(text)?;
    std::thread::sleep(Duration::from_millis(25));

    let inputs = [
        vk_input(VK_CONTROL, false),
        vk_input(VK_V, false),
        vk_input(VK_V, true),
        vk_input(VK_CONTROL, true),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent == 0 {
        return Err(anyhow!("SendInput Ctrl+V returned 0"));
    }

    if let Some(prev_text) = previous {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(180));
            if let Ok(mut cb) = Clipboard::new() {
                let _ = cb.set_text(prev_text);
            }
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_delta_never_deletes_or_rewrites_committed_sentences() {
        assert_eq!(
            compute_append_delta("", "سلام دنیا."),
            Some("سلام دنیا.".to_string())
        );
        assert_eq!(
            compute_append_delta("سلام دنیا.", "سلام دنیا. خوبی؟"),
            Some(" خوبی؟".to_string())
        );
        assert_eq!(compute_append_delta("سلام دنیا.", "سلام دنیا."), None);
        // Earlier punctuation revision must NOT rewrite — only append new trailing words.
        assert_eq!(
            compute_append_delta("خب سلام علیکم.", "خب، سلام علیکم. من خوبم."),
            Some(" من خوبم.".to_string())
        );
        assert_eq!(
            compute_append_delta("خب سلام علیکم.", "خب، سلام علیکم."),
            None
        );
    }
}
