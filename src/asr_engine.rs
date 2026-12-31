use crate::config::LanguageMode;
use std::sync::Arc;
use tinyasr::{Event, Models, Options, SAMPLE_RATE, Session, Word};
use tracing::{debug, info};

/// Faithful word concatenation honoring TinyASR's `join` flag (zero semantic rewriting).
pub fn join_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        let t = w.text.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() && !w.join {
            // Avoid double space before closing punctuation if the engine emitted a standalone token.
            let no_leading_space = matches!(
                t,
                "." | "," | "!" | "?" | ";" | ":" | "،" | "؛" | "؟" | ")" | "]" | "}"
            );
            if !no_leading_space {
                out.push(' ');
            }
        }
        out.push_str(t);
    }
    out
}

/// Combines committed text, open re-decoded text, and streaming tail into a live preview string.
pub fn combine_preview(committed: &str, open: &str, tail: &str) -> String {
    let mut out = String::new();
    for part in [committed, open, tail] {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(p);
    }
    out
}

/// Simple ergonomic wrapper that avoids self-referential lifetimes by running `Session`
/// inside a dedicated session thread function `run_live_session`.
pub struct LiveSessionState {
    pub committed_words: Vec<Word>,
    pub open_words: Vec<Word>,
    pub tail_words: Vec<Word>,
    pub detected_lang: String,
    pub silence_samples: u64,
    pub total_samples: u64,
    pub has_ever_spoken: bool,
    pub last_rms: f32,
    energy_hangover_samples: u64,
}

impl LiveSessionState {
    pub fn new(initial_lang: &str) -> Self {
        Self {
            committed_words: Vec::new(),
            open_words: Vec::new(),
            tail_words: Vec::new(),
            detected_lang: initial_lang.to_string(),
            silence_samples: 0,
            total_samples: 0,
            has_ever_spoken: false,
            last_rms: 0.0,
            energy_hangover_samples: 0,
        }
    }

    pub fn committed_text(&self) -> String {
        join_words(&self.committed_words)
    }

    pub fn open_text(&self) -> String {
        join_words(&self.open_words)
    }

    pub fn tail_text(&self) -> String {
        join_words(&self.tail_words)
    }

    pub fn final_text(&self) -> String {
        join_words(&self.committed_words).trim().to_string()
    }

    pub fn silence_secs(&self) -> f32 {
        self.silence_samples as f32 / SAMPLE_RATE as f32
    }

    pub fn elapsed_secs(&self) -> f32 {
        self.total_samples as f32 / SAMPLE_RATE as f32
    }

    pub fn update_silence(&mut self, samples: &[f32], got_new_speech_words: bool) {
        self.total_samples += samples.len() as u64;
        if samples.is_empty() {
            return;
        }
        let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
        let rms = (sum_sq / samples.len() as f32).sqrt();
        self.last_rms = rms;

        // Sensitive enough for quiet natural speech without triggering on tiny fan hum.
        // Hangover of 0.6s prevents brief intra-word/breath dips from incrementing silence.
        let speech_threshold = 0.012_f32;
        if rms >= speech_threshold || got_new_speech_words {
            self.silence_samples = 0;
            self.has_ever_spoken = true;
            self.energy_hangover_samples = (SAMPLE_RATE as f32 * 0.6) as u64;
        } else if self.energy_hangover_samples > 0 {
            let dec = self.energy_hangover_samples.min(samples.len() as u64);
            self.energy_hangover_samples -= dec;
            // Don't count hangover toward silence timeout.
        } else {
            self.silence_samples += samples.len() as u64;
        }
    }

    pub fn apply_events(&mut self, events: Vec<Event>) -> bool {
        let mut changed = false;
        let mut got_words = false;
        for ev in events {
            match ev {
                Event::Commit(ws) => {
                    if !ws.is_empty() {
                        got_words = true;
                        self.committed_words.extend(ws);
                        changed = true;
                    }
                }
                Event::Replace(ws) => {
                    self.committed_words = ws;
                    changed = true;
                }
                Event::Partial { open, tail } => {
                    if !open.is_empty() || !tail.is_empty() {
                        got_words = true;
                    }
                    if self.open_words != open || self.tail_words != tail {
                        self.open_words = open;
                        self.tail_words = tail;
                        changed = true;
                    }
                }
                Event::Language(lang) => {
                    if self.detected_lang != lang {
                        info!("TinyASR language detected: {lang}");
                        self.detected_lang = lang;
                        changed = true;
                    }
                }
                Event::Eou { at, p } => {
                    debug!("TinyASR EOU at={at:.2}s p={p:.2}");
                }
            }
        }
        if got_words {
            self.silence_samples = 0;
            self.has_ever_spoken = true;
        }
        changed
    }
}

/// Command sent into the active recognition session.
pub enum AsrCommand {
    Audio(Vec<f32>),
    Finish { stop_reason: String },
    Cancel,
}

/// Update emitted by the live recognition session.
#[derive(Debug, Clone)]
pub enum AsrUpdate {
    Live {
        committed: String,
        open: String,
        tail: String,
        language: String,
        elapsed_secs: f32,
        silence_secs: f32,
        level: f32,
    },
    SilenceTimeout,
    Finished {
        text: String,
        language: String,
        duration_secs: f32,
        stop_reason: String,
    },
    Cancelled,
}

/// Runs a single streaming TinyASR session synchronously on the current thread.
/// Borrowing `models` avoids any unsafe self-referential struct completely!
pub fn run_live_session(
    models: Arc<Models>,
    lang_mode: LanguageMode,
    beam_size: usize,
    low_cpu: bool,
    auto_stop_on_silence: bool,
    silence_timeout_secs: u32,
    rx: std::sync::mpsc::Receiver<AsrCommand>,
    mut on_update: impl FnMut(AsrUpdate),
) {
    let langs = lang_mode.tinyasr_langs();
    let start_lang = match lang_mode {
        LanguageMode::Persian => "fa",
        LanguageMode::English => "en",
        LanguageMode::Auto => "fa",
    };

    let opt = Options {
        start_lang: start_lang.to_string(),
        clock: None,
        decode_rtf: 0.1,
        beam: beam_size,
        low_cpu,
    };

    let mut session = Session::new(&models, langs, opt);
    let mut state = LiveSessionState::new(session.lang());
    let mut stop_reason = "manual".to_string();
    let mut cancelled = false;
    let mut last_ui_emit = std::time::Instant::now();
    let timeout_secs = silence_timeout_secs.max(3) as f32;

    info!(
        "Started TinyASR live session (langs={:?}, beam={}, low_cpu={}, silence_timeout={}s)",
        langs, beam_size, low_cpu, silence_timeout_secs
    );

    // Feed audio in ~160ms chunks to keep live responsiveness high and CPU low.
    let mut pending_audio: Vec<f32> = Vec::with_capacity(SAMPLE_RATE as usize / 2);
    let min_push = (SAMPLE_RATE as usize / 10) * 2; // 200 ms

    while let Ok(cmd) = rx.recv() {
        match cmd {
            AsrCommand::Audio(chunk) => {
                // Drain any additional queued audio chunks so we never build up lag.
                pending_audio.extend_from_slice(&chunk);
                while let Ok(next) = rx.try_recv() {
                    match next {
                        AsrCommand::Audio(more) => pending_audio.extend_from_slice(&more),
                        AsrCommand::Finish { stop_reason: sr } => {
                            if !pending_audio.is_empty() {
                                let events = session.push(&pending_audio);
                                let _ = state.apply_events(events);
                                state.update_silence(&pending_audio, false);
                                pending_audio.clear();
                            }
                            stop_reason = sr;
                            let events = session.finish();
                            state.apply_events(events);
                            on_update(AsrUpdate::Finished {
                                text: state.final_text(),
                                language: state.detected_lang.clone(),
                                duration_secs: state.elapsed_secs(),
                                stop_reason,
                            });
                            return;
                        }
                        AsrCommand::Cancel => {
                            info!("TinyASR session cancelled");
                            on_update(AsrUpdate::Cancelled);
                            return;
                        }
                    }
                }

                // Always track silence continuously even before pushing to TinyASR.
                let chunk_for_silence = pending_audio.clone();
                let mut got_new_words = false;
                let mut text_changed = false;

                if pending_audio.len() >= min_push {
                    let events = session.push(&pending_audio);
                    got_new_words = events.iter().any(|e| match e {
                        Event::Commit(w) => !w.is_empty(),
                        Event::Partial { open, tail } => !open.is_empty() || !tail.is_empty(),
                        _ => false,
                    });
                    text_changed = state.apply_events(events);
                    state.update_silence(&pending_audio, got_new_words);
                    pending_audio.clear();
                } else {
                    // Track RMS immediately on small chunks for responsive meter.
                    let sum_sq: f32 = chunk_for_silence.iter().map(|s| s * s).sum();
                    if !chunk_for_silence.is_empty() {
                        state.last_rms = (sum_sq / chunk_for_silence.len() as f32).sqrt();
                    }
                    let _ = got_new_words;
                }

                // Check silence timeout (e.g. 10 consecutive seconds of silence).
                if auto_stop_on_silence && state.silence_secs() >= timeout_secs {
                    info!(
                        "Silence timeout reached ({:.1}s >= {:.1}s); finalizing recording",
                        state.silence_secs(),
                        timeout_secs
                    );
                    on_update(AsrUpdate::SilenceTimeout);
                    stop_reason = "silence_timeout".to_string();
                    break;
                }

                // Throttle UI updates to ~12 Hz unless text changed.
                if text_changed || last_ui_emit.elapsed().as_millis() >= 80 {
                    last_ui_emit = std::time::Instant::now();
                    let level = (state.last_rms * 6.0).clamp(0.0, 1.0);
                    on_update(AsrUpdate::Live {
                        committed: state.committed_text(),
                        open: state.open_text(),
                        tail: state.tail_text(),
                        language: state.detected_lang.clone(),
                        elapsed_secs: state.elapsed_secs(),
                        silence_secs: state.silence_secs(),
                        level,
                    });
                }
            }
            AsrCommand::Finish { stop_reason: sr } => {
                stop_reason = sr;
                break;
            }
            AsrCommand::Cancel => {
                cancelled = true;
                break;
            }
        }
    }

    if cancelled {
        info!("TinyASR session cancelled");
        on_update(AsrUpdate::Cancelled);
        return;
    }

    if !pending_audio.is_empty() {
        let events = session.push(&pending_audio);
        let _ = state.apply_events(events);
        state.update_silence(&pending_audio, false);
    }

    let events = session.finish();
    state.apply_events(events);
    let final_text = state.final_text();
    let duration = state.elapsed_secs();
    info!(
        "TinyASR session finished: lang={}, duration={:.2}s, reason={}, chars={}",
        state.detected_lang,
        duration,
        stop_reason,
        final_text.chars().count()
    );
    on_update(AsrUpdate::Finished {
        text: final_text,
        language: state.detected_lang,
        duration_secs: duration,
        stop_reason,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, join: bool) -> Word {
        Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.2,
            join,
        }
    }

    #[test]
    fn joins_persian_and_english_words_faithfully() {
        let ws = vec![
            word("سلام", false),
            word("world", false),
            word(".", false),
            word("خوبی", false),
            word("؟", false),
        ];
        assert_eq!(join_words(&ws), "سلام world. خوبی؟");
    }

    #[test]
    fn tracks_silence_with_hangover_and_resets_on_speech() {
        let mut st = LiveSessionState::new("fa");
        let silence_1s = vec![0.0_f32; SAMPLE_RATE as usize];
        let speech_half = vec![0.05_f32; SAMPLE_RATE as usize / 2];

        st.update_silence(&speech_half, false);
        assert_eq!(st.silence_secs(), 0.0);
        assert!(st.has_ever_spoken);

        // First 1s includes 0.6s hangover -> only ~0.4s counted as silence
        st.update_silence(&silence_1s, false);
        assert!(st.silence_secs() < 0.6);

        // Subsequent 10s of silence accumulates past default timeout
        for _ in 0..10 {
            st.update_silence(&silence_1s, false);
        }
        assert!(st.silence_secs() >= 10.0);

        // Speaking again immediately resets silence timer
        st.update_silence(&speech_half, false);
        assert_eq!(st.silence_secs(), 0.0);
    }

    #[test]
    fn combines_preview_cleanly() {
        assert_eq!(combine_preview("Hello", "world", "now"), "Hello world now");
        assert_eq!(combine_preview("", "سلام", ""), "سلام");
    }
}
