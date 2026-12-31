use anyhow::{Context, Result, anyhow};
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tinyasr::{Files, Models};
use tracing::{info, warn};

pub const ASR_MODEL_URL: &str =
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-fa.tzf.gz";
pub const VAD_MODEL_URL: &str =
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/silero_vad.onnx.gz";

pub const ASR_FILENAME: &str = "en-fa.tzf";
pub const ASR_GZ_FILENAME: &str = "en-fa.tzf.gz";
pub const VAD_FILENAME: &str = "silero_vad.onnx";
pub const VAD_GZ_FILENAME: &str = "silero_vad.onnx.gz";

#[derive(Debug, Clone, PartialEq)]
pub enum ModelStatus {
    Missing,
    Ready {
        asr_bytes: u64,
        vad_bytes: u64,
        asr_path: PathBuf,
        vad_path: PathBuf,
    },
    Downloading {
        item: String,
        downloaded: u64,
        total: Option<u64>,
        fraction: f32,
        step: usize,
        steps: usize,
    },
    Decompressing {
        item: String,
    },
    Loading,
    Error(String),
}

impl ModelStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, ModelStatus::Ready { .. })
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            ModelStatus::Downloading { .. } | ModelStatus::Decompressing { .. } | ModelStatus::Loading
        )
    }

    pub fn summary(&self) -> String {
        match self {
            ModelStatus::Missing => "Model not downloaded".to_string(),
            ModelStatus::Ready {
                asr_bytes,
                vad_bytes,
                ..
            } => format!(
                "Ready (en-fa: {}, VAD: {})",
                crate::config::format_bytes(*asr_bytes),
                crate::config::format_bytes(*vad_bytes)
            ),
            ModelStatus::Downloading {
                item,
                downloaded,
                total,
                step,
                steps,
                ..
            } => {
                if let Some(tot) = total {
                    format!(
                        "Downloading {} ({}/{}) — {} / {}",
                        item,
                        step,
                        steps,
                        crate::config::format_bytes(*downloaded),
                        crate::config::format_bytes(*tot)
                    )
                } else {
                    format!(
                        "Downloading {} ({}/{}) — {}",
                        item,
                        step,
                        steps,
                        crate::config::format_bytes(*downloaded)
                    )
                }
            }
            ModelStatus::Decompressing { item } => format!("Extracting {item}…"),
            ModelStatus::Loading => "Loading TinyASR model into memory…".to_string(),
            ModelStatus::Error(e) => format!("Error: {e}"),
        }
    }
}

pub fn asr_path(model_dir: &Path) -> PathBuf {
    model_dir.join(ASR_FILENAME)
}

pub fn vad_path(model_dir: &Path) -> PathBuf {
    model_dir.join(VAD_FILENAME)
}

/// Checks whether both uncompressed model files exist in `model_dir`.
/// Also detects pre-placed `.gz` archives and extracts them without re-downloading.
pub fn inspect_model_dir(model_dir: &Path) -> ModelStatus {
    let asr = asr_path(model_dir);
    let vad = vad_path(model_dir);

    if asr.is_file() && vad.is_file() {
        let asr_bytes = fs::metadata(&asr).map(|m| m.len()).unwrap_or(0);
        let vad_bytes = fs::metadata(&vad).map(|m| m.len()).unwrap_or(0);
        if asr_bytes > 1_000_000 && vad_bytes > 100_000 {
            return ModelStatus::Ready {
                asr_bytes,
                vad_bytes,
                asr_path: asr,
                vad_path: vad,
            };
        }
    }
    ModelStatus::Missing
}

/// Ensures both `en-fa.tzf` and `silero_vad.onnx` are present in `model_dir`.
/// Reuses existing uncompressed files or local `.gz` files without unnecessary downloads.
pub fn ensure_models_present<F>(
    model_dir: &Path,
    cancel: &Arc<AtomicBool>,
    mut on_status: F,
) -> Result<(PathBuf, PathBuf)>
where
    F: FnMut(ModelStatus),
{
    fs::create_dir_all(model_dir)
        .with_context(|| format!("Cannot create model folder: {}", model_dir.display()))?;

    let asr_out = asr_path(model_dir);
    let asr_gz = model_dir.join(ASR_GZ_FILENAME);
    let vad_out = vad_path(model_dir);
    let vad_gz = model_dir.join(VAD_GZ_FILENAME);

    let need_asr = !is_valid_file(&asr_out, 1_000_000);
    let need_vad = !is_valid_file(&vad_out, 100_000);

    let total_steps = (need_asr as usize) + (need_vad as usize);
    let mut step = 0usize;

    if need_asr {
        step += 1;
        if !is_valid_file(&asr_gz, 1_000_000) {
            info!("Downloading TinyASR en-fa model to {}", asr_gz.display());
            download_file(
                ASR_MODEL_URL,
                &asr_gz,
                "en-fa.tzf.gz",
                step,
                total_steps,
                cancel,
                &mut on_status,
            )?;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("Download cancelled"));
        }
        on_status(ModelStatus::Decompressing {
            item: ASR_FILENAME.to_string(),
        });
        decompress_gzip(&asr_gz, &asr_out)?;
        let _ = fs::remove_file(&asr_gz);
    }

    if need_vad {
        step += 1;
        if !is_valid_file(&vad_gz, 100_000) {
            info!("Downloading Silero VAD model to {}", vad_gz.display());
            download_file(
                VAD_MODEL_URL,
                &vad_gz,
                "silero_vad.onnx.gz",
                step,
                total_steps,
                cancel,
                &mut on_status,
            )?;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("Download cancelled"));
        }
        on_status(ModelStatus::Decompressing {
            item: VAD_FILENAME.to_string(),
        });
        decompress_gzip(&vad_gz, &vad_out)?;
        let _ = fs::remove_file(&vad_gz);
    }

    let asr_bytes = fs::metadata(&asr_out)?.len();
    let vad_bytes = fs::metadata(&vad_out)?.len();
    on_status(ModelStatus::Ready {
        asr_bytes,
        vad_bytes,
        asr_path: asr_out.clone(),
        vad_path: vad_out.clone(),
    });
    Ok((asr_out, vad_out))
}

fn is_valid_file(path: &Path, min_bytes: u64) -> bool {
    path.is_file() && fs::metadata(path).map(|m| m.len() >= min_bytes).unwrap_or(false)
}

fn download_file<F>(
    url: &str,
    dest: &Path,
    label: &str,
    step: usize,
    steps: usize,
    cancel: &Arc<AtomicBool>,
    on_status: &mut F,
) -> Result<()>
where
    F: FnMut(ModelStatus),
{
    let part = dest.with_extension("part");
    let tls_config = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls_config)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build();
    let agent: ureq::Agent = config.into();

    let response = agent
        .get(url)
        .header("User-Agent", "VoiceFlow/0.1")
        .call()
        .with_context(|| format!("Failed to connect to {url}"))?;

    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = response.into_body().into_reader();
    let mut file = File::create(&part)
        .with_context(|| format!("Cannot create temporary file {}", part.display()))?;

    let mut buf = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_report: u64 = 0;

    on_status(ModelStatus::Downloading {
        item: label.to_string(),
        downloaded: 0,
        total,
        fraction: 0.0,
        step,
        steps,
    });

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&part);
            return Err(anyhow!("Download cancelled"));
        }
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("Network error while downloading {label}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;

        if downloaded - last_report >= 128 * 1024 || total.is_some_and(|t| downloaded >= t) {
            last_report = downloaded;
            let fraction = match total {
                Some(t) if t > 0 => (downloaded as f32 / t as f32).clamp(0.0, 1.0),
                _ => 0.0,
            };
            on_status(ModelStatus::Downloading {
                item: label.to_string(),
                downloaded,
                total,
                fraction,
                step,
                steps,
            });
        }
    }

    file.flush()?;
    drop(file);

    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(&part, dest)?;
    Ok(())
}

fn decompress_gzip(gz_path: &Path, out_path: &Path) -> Result<()> {
    let tmp = out_path.with_extension("tmp");
    let gz_file =
        File::open(gz_path).with_context(|| format!("Cannot open {}", gz_path.display()))?;
    let mut decoder = GzDecoder::new(BufReader::new(gz_file));
    let mut out = File::create(&tmp)
        .with_context(|| format!("Cannot create {}", tmp.display()))?;
    std::io::copy(&mut decoder, &mut out)
        .with_context(|| format!("Failed to decompress {}", gz_path.display()))?;
    out.flush()?;
    drop(out);

    if out_path.exists() {
        let _ = fs::remove_file(out_path);
    }
    fs::rename(&tmp, out_path)?;
    Ok(())
}

/// Loads `tinyasr::Models` from the local model directory.
pub fn load_models(model_dir: &Path, threads: usize) -> Result<Arc<Models>> {
    let asr_file = asr_path(model_dir);
    let vad_file = vad_path(model_dir);
    if !asr_file.is_file() {
        return Err(anyhow!(
            "Missing ASR model file: {}",
            asr_file.display()
        ));
    }
    if !vad_file.is_file() {
        return Err(anyhow!(
            "Missing VAD model file: {}",
            vad_file.display()
        ));
    }
    info!(
        "Loading TinyASR from {} (threads={})",
        model_dir.display(),
        threads
    );
    let asr_bytes = fs::read(&asr_file)
        .with_context(|| format!("Failed to read {}", asr_file.display()))?;
    let vad_bytes = fs::read(&vad_file)
        .with_context(|| format!("Failed to read {}", vad_file.display()))?;
    let mut models = Models::load(Files {
        asr: &asr_bytes,
        vad: &vad_bytes,
    })
    .map_err(|e| anyhow!("Failed to load TinyASR model: {e}"))?;
    models.set_threads(threads);
    let langs = models.langs();
    info!("TinyASR loaded successfully. Languages: {:?}", langs);
    if !langs.iter().any(|l| l.eq_ignore_ascii_case("fa")) {
        warn!("Loaded model does not list 'fa' among its languages: {langs:?}");
    }
    Ok(Arc::new(models))
}
