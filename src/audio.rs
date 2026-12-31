use anyhow::{Context, Result, anyhow};
use chrono::Local;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use hound::{SampleFormat as WavSampleFormat, WavReader, WavSpec, WavWriter};
use parking_lot::Mutex;
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{Fft, FixedSync, Resampler};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use tracing::{error, info, warn};

pub const TARGET_SAMPLE_RATE: u32 = tinyasr::SAMPLE_RATE; // 16_000 Hz

/// Lists available Windows audio input (microphone) devices.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for dev in devices {
            if let Ok(desc) = dev.description() {
                let name = desc.name().to_string();
                if !name.is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

fn find_input_device(preferred: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    if let Some(target) = preferred.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(devices) = host.input_devices()
    {
        for dev in devices {
            if let Ok(desc) = dev.description()
                && desc.name() == target
            {
                return Ok(dev);
            }
        }
        warn!("Preferred microphone '{target}' not found; falling back to system default");
    }
    host.default_input_device()
        .ok_or_else(|| anyhow!("No microphone / audio input device found"))
}

/// Active audio recording session that simultaneously:
/// 1. Saves original recorded audio to a temporary WAV file inside `data_dir/tmp/`.
/// 2. Mixes to mono f32, resamples to 16 kHz via `rubato` (when needed), and streams chunks to TinyASR.
///
/// Dropping or cancelling deletes the temp WAV file unless `finalize()` is called.
pub struct ActiveRecording {
    _stream: Stream,
    stop_flag: Arc<AtomicBool>,
    temp_wav_path: PathBuf,
    writer: Arc<Mutex<Option<WavWriter<BufWriter<File>>>>>,
    sample_rate: u32,
    samples_written: Arc<AtomicUsize>,
    finalized: bool,
}

impl ActiveRecording {
    pub fn start(
        preferred_mic: Option<&str>,
        temp_dir: &Path,
        asr_audio_tx: Sender<crate::asr_engine::AsrCommand>,
    ) -> Result<Self> {
        fs::create_dir_all(temp_dir)?;
        let device = find_input_device(preferred_mic)?;
        let dev_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "Microphone".to_string());
        let supported = device
            .default_input_config()
            .context("Failed to query microphone input format")?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let in_rate = config.sample_rate;
        let channels = config.channels as usize;

        info!(
            "Opening microphone '{dev_name}' ({in_rate} Hz, {channels} ch, {sample_format:?})"
        );

        let stamp = Local::now().format("%Y%m%d_%H%M%S_%3f");
        let temp_wav_path = temp_dir.join(format!("recording_{stamp}.wav.tmp"));
        let wav_spec = WavSpec {
            channels: 1,
            sample_rate: TARGET_SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: WavSampleFormat::Int,
        };
        let wav_writer = WavWriter::create(&temp_wav_path, wav_spec)
            .with_context(|| format!("Cannot create temp WAV {}", temp_wav_path.display()))?;
        let writer = Arc::new(Mutex::new(Some(wav_writer)));
        let samples_written = Arc::new(AtomicUsize::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        // Mono resampler state if input rate != 16_000 Hz.
        let chunk_in = (in_rate as usize / 25).clamp(256, 4096); // ~40ms chunks
        let resampler: Option<Fft<f32>> = if in_rate != TARGET_SAMPLE_RATE {
            match Fft::<f32>::new(
                in_rate as usize,
                TARGET_SAMPLE_RATE as usize,
                chunk_in,
                2,
                1,
                FixedSync::Input,
            ) {
                Ok(r) => Some(r),
                Err(e) => {
                    warn!("Rubato FFT resampler init failed ({e}); using linear fallback");
                    None
                }
            }
        } else {
            None
        };

        let mut processor = MonoResamplePipeline {
            in_rate,
            channels: channels.max(1),
            chunk_in,
            resampler,
            in_buf: Vec::with_capacity(chunk_in * 2),
            writer: writer.clone(),
            samples_written: samples_written.clone(),
            asr_tx: asr_audio_tx,
            stop_flag: stop_flag.clone(),
        };

        let err_fn = |err| {
            error!("CPAL input stream error: {err}");
        };

        let stream = match sample_format {
            SampleFormat::F32 => device.build_input_stream(
                config,
                move |data: &[f32], _| processor.push_f32(data),
                err_fn,
                None,
            )?,
            SampleFormat::I16 => device.build_input_stream(
                config,
                move |data: &[i16], _| {
                    let mono_f32: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    processor.push_f32(&mono_f32);
                },
                err_fn,
                None,
            )?,
            SampleFormat::U16 => device.build_input_stream(
                config,
                move |data: &[u16], _| {
                    let mono_f32: Vec<f32> = data
                        .iter()
                        .map(|&s| (s as f32 - 32768.0) / 32768.0)
                        .collect();
                    processor.push_f32(&mono_f32);
                },
                err_fn,
                None,
            )?,
            other => {
                return Err(anyhow!("Unsupported microphone sample format: {other:?}"));
            }
        };

        stream.play().context("Failed to start audio capture stream")?;

        Ok(Self {
            _stream: stream,
            stop_flag,
            temp_wav_path,
            writer,
            sample_rate: TARGET_SAMPLE_RATE,
            samples_written,
            finalized: false,
        })
    }

    pub fn stop_stream(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
    }

    /// Finalizes the WAV file and moves it into `recordings_dir`.
    pub fn finalize(mut self, recordings_dir: &Path) -> Result<(PathBuf, f32)> {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.finalized = true;
        // Drop the stream first so no more callbacks invoke the writer.
        let writer = self.writer.lock().take();
        if let Some(w) = writer {
            w.finalize().context("Failed to finalize WAV recording")?;
        }

        fs::create_dir_all(recordings_dir)?;
        let stamp = Local::now().format("%Y%m%d_%H%M%S_%3f");
        let final_path = recordings_dir.join(format!("voiceflow_{stamp}.wav"));
        if let Err(_) = fs::rename(&self.temp_wav_path, &final_path) {
            // Fallback across volumes/drives if temp dir changed.
            fs::copy(&self.temp_wav_path, &final_path)?;
            let _ = fs::remove_file(&self.temp_wav_path);
        }

        let total = self.samples_written.load(Ordering::Relaxed);
        let duration_secs = total as f32 / self.sample_rate as f32;
        info!(
            "Saved recording {} ({:.2}s)",
            final_path.display(),
            duration_secs
        );
        Ok((final_path, duration_secs))
    }

    /// Cancels recording and deletes the temporary WAV file so no cancelled audio is retained.
    pub fn cancel(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.finalized = true;
        let _ = self.writer.lock().take();
        if self.temp_wav_path.exists() {
            let _ = fs::remove_file(&self.temp_wav_path);
            info!("Removed cancelled temp audio {}", self.temp_wav_path.display());
        }
    }
}

impl Drop for ActiveRecording {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if !self.finalized {
            let _ = self.writer.lock().take();
            if self.temp_wav_path.exists() {
                let _ = fs::remove_file(&self.temp_wav_path);
            }
        }
    }
}

struct MonoResamplePipeline {
    in_rate: u32,
    channels: usize,
    chunk_in: usize,
    resampler: Option<Fft<f32>>,
    in_buf: Vec<f32>,
    writer: Arc<Mutex<Option<WavWriter<BufWriter<File>>>>>,
    samples_written: Arc<AtomicUsize>,
    asr_tx: Sender<crate::asr_engine::AsrCommand>,
    stop_flag: Arc<AtomicBool>,
}

impl MonoResamplePipeline {
    fn push_f32(&mut self, interleaved: &[f32]) {
        if self.stop_flag.load(Ordering::Relaxed) || interleaved.is_empty() {
            return;
        }

        if self.channels == 1 {
            self.in_buf.extend_from_slice(interleaved);
        } else {
            let inv = 1.0 / self.channels as f32;
            for frame in interleaved.chunks(self.channels) {
                let sum: f32 = frame.iter().copied().sum();
                self.in_buf.push(sum * inv);
            }
        }

        if self.in_rate == TARGET_SAMPLE_RATE {
            let samples = std::mem::take(&mut self.in_buf);
            self.emit_16k(&samples);
            return;
        }

        if let Some(resampler) = self.resampler.as_mut() {
            let needed = resampler.input_frames_next();
            let mut produced: Vec<Vec<f32>> = Vec::new();
            while self.in_buf.len() >= needed {
                let chunk: Vec<f32> = self.in_buf.drain(..needed).collect();
                let in_vecs = [chunk];
                let Ok(in_adapter) = SequentialSliceOfVecs::new(&in_vecs, 1, needed) else {
                    break;
                };
                let out_len = resampler.output_frames_max();
                let mut out_vecs = vec![vec![0.0_f32; out_len]];
                let Ok(mut out_adapter) = SequentialSliceOfVecs::new_mut(&mut out_vecs, 1, out_len)
                else {
                    break;
                };
                if let Ok((_, nbr_out)) =
                    resampler.process_into_buffer(&in_adapter, &mut out_adapter, None)
                    && nbr_out > 0
                {
                    produced.push(out_vecs[0][..nbr_out].to_vec());
                }
            }
            for buf in produced {
                self.emit_16k(&buf);
            }
        } else {
            // Simple linear interpolation fallback when input rate cannot initialize FFT resampler.
            let ratio = self.in_rate as f64 / TARGET_SAMPLE_RATE as f64;
            if self.in_buf.len() >= self.chunk_in {
                let chunk: Vec<f32> = self.in_buf.drain(..self.chunk_in).collect();
                let out_len = (chunk.len() as f64 / ratio).floor() as usize;
                let mut out = Vec::with_capacity(out_len);
                for i in 0..out_len {
                    let pos = i as f64 * ratio;
                    let idx = pos as usize;
                    let frac = (pos - idx as f64) as f32;
                    let s0 = chunk[idx.min(chunk.len() - 1)];
                    let s1 = chunk[(idx + 1).min(chunk.len() - 1)];
                    out.push(s0 + (s1 - s0) * frac);
                }
                self.emit_16k(&out);
            }
        }
    }

    fn emit_16k(&self, samples: &[f32]) {
        if samples.is_empty() || self.stop_flag.load(Ordering::Relaxed) {
            return;
        }
        if let Some(mut guard) = self.writer.try_lock()
            && let Some(w) = guard.as_mut()
        {
            for &s in samples {
                let pcm = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                let _ = w.write_sample(pcm);
            }
            self.samples_written
                .fetch_add(samples.len(), Ordering::Relaxed);
        }
        let _ = self
            .asr_tx
            .send(crate::asr_engine::AsrCommand::Audio(samples.to_vec()));
    }
}

/// Lightweight on-demand WAV audio player for history playback (0% idle CPU).
pub struct AudioPlayer {
    stop_flag: Arc<AtomicBool>,
    playing_id: Arc<Mutex<Option<i64>>>,
}

impl AudioPlayer {
    pub fn new() -> Self {
        Self {
            stop_flag: Arc::new(AtomicBool::new(false)),
            playing_id: Arc::new(Mutex::new(None)),
        }
    }

    pub fn playing_entry_id(&self) -> Option<i64> {
        *self.playing_id.lock()
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        *self.playing_id.lock() = None;
    }

    pub fn toggle_play<F>(&self, entry_id: i64, wav_path: PathBuf, on_change: F) -> Result<()>
    where
        F: Fn() + Send + Sync + 'static,
    {
        if self.playing_entry_id() == Some(entry_id) {
            self.stop();
            on_change();
            return Ok(());
        }

        // Stop any currently playing audio cleanly.
        self.stop();
        thread::sleep(std::time::Duration::from_millis(20));

        let (pcm_samples, src_rate) = read_wav_mono_f32(&wav_path)?;
        if pcm_samples.is_empty() {
            return Err(anyhow!("Audio file is empty"));
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let playing_id = self.playing_id.clone();
        *playing_id.lock() = Some(entry_id);
        let my_stop = stop_flag.clone();
        // Replace controller stop flag.
        self.stop_flag.store(false, Ordering::SeqCst);
        let shared_stop = self.stop_flag.clone();

        on_change();

        thread::Builder::new()
            .name("voiceflow-playback".to_string())
            .spawn(move || {
                let res = play_samples(&pcm_samples, src_rate, &shared_stop, &my_stop);
                if let Err(e) = res {
                    error!("Playback error: {e}");
                }
                let mut guard = playing_id.lock();
                if *guard == Some(entry_id) {
                    *guard = None;
                }
                drop(guard);
                on_change();
            })?;

        Ok(())
    }
}

fn read_wav_mono_f32(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut reader =
        WavReader::open(path).with_context(|| format!("Cannot open WAV file {}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let raw: Vec<f32> = match spec.sample_format {
        WavSampleFormat::Int => {
            let max_val = (1_i64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
            reader
                .samples::<i32>()
                .filter_map(|s| s.ok())
                .map(|s| s as f32 / max_val)
                .collect()
        }
        WavSampleFormat::Float => reader.samples::<f32>().filter_map(|s| s.ok()).collect(),
    };
    let mono = if channels == 1 {
        raw
    } else {
        let inv = 1.0 / channels as f32;
        raw.chunks(channels)
            .map(|ch| ch.iter().copied().sum::<f32>() * inv)
            .collect()
    };
    Ok((mono, spec.sample_rate))
}

fn play_samples(
    mono: &[f32],
    src_rate: u32,
    shared_stop: &Arc<AtomicBool>,
    my_stop: &Arc<AtomicBool>,
) -> Result<()> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("No audio output device found"))?;
    let supported = device.default_output_config()?;
    let config: StreamConfig = supported.into();
    let dst_rate = config.sample_rate;
    let out_channels = config.channels as usize;

    // Simple linear resample to match output device sample rate cleanly.
    let resampled: Vec<f32> = if dst_rate == src_rate {
        mono.to_vec()
    } else {
        let ratio = src_rate as f64 / dst_rate as f64;
        let out_len = (mono.len() as f64 / ratio).floor() as usize;
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let pos = i as f64 * ratio;
            let idx = pos as usize;
            let frac = (pos - idx as f64) as f32;
            let s0 = mono[idx.min(mono.len() - 1)];
            let s1 = mono[(idx + 1).min(mono.len() - 1)];
            out.push(s0 + (s1 - s0) * frac);
        }
        out
    };

    let data = Arc::new(resampled);
    let cursor = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));

    let d_clone = data.clone();
    let c_clone = cursor.clone();
    let done_clone = done.clone();
    let s1 = shared_stop.clone();
    let s2 = my_stop.clone();

    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], _| {
            if s1.load(Ordering::Relaxed) || s2.load(Ordering::Relaxed) {
                out.fill(0.0);
                done_clone.store(true, Ordering::SeqCst);
                return;
            }
            let frames = out.len() / out_channels.max(1);
            let start = c_clone.load(Ordering::Relaxed);
            for i in 0..frames {
                let idx = start + i;
                let sample = d_clone.get(idx).copied().unwrap_or(0.0);
                for ch in 0..out_channels {
                    out[i * out_channels + ch] = sample;
                }
            }
            let next = start + frames;
            c_clone.store(next, Ordering::Relaxed);
            if next >= d_clone.len() {
                done_clone.store(true, Ordering::SeqCst);
            }
        },
        |err| error!("CPAL output stream error: {err}"),
        None,
    )?;

    stream.play()?;
    while !done.load(Ordering::Relaxed)
        && !shared_stop.load(Ordering::Relaxed)
        && !my_stop.load(Ordering::Relaxed)
    {
        thread::sleep(std::time::Duration::from_millis(40));
    }
    drop(stream);
    Ok(())
}
