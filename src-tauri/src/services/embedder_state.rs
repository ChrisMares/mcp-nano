use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use tracing::info;

use crate::models::response::ModelStatusResponse;
use crate::services::embedders::dense::InferenceDevice;
use crate::services::embedders::EncodeQuery;
use crate::services::embedders::{Bm25Embedder, DenseEmbedder, Reranker};

/// Tauri-managed state holding ONNX embedder + reranker sessions.
///
/// Sessions are loaded once at startup. Register via
/// `app.manage(Arc::new(state))` so controllers and worker tasks can share
/// a single cheap reference (`State<'_, Arc<EmbedderState>>`).
pub struct EmbedderState {
    pub dense: DenseEmbedder,
    pub reranker: Reranker,
    pub bm25: Bm25Embedder,
    device_mode: String,
    cpu_reason: Option<String>,
    reranker_cpu_reason: Option<String>,
}

impl EmbedderState {
    /// Load all three embedders from `resources/models/{arctic-embed-xs,minilm-l6-v2}`.
    pub fn load(models_dir: &Path) -> Result<Self> {
        Self::load_with_worker(models_dir, None)
    }

    pub fn load_with_worker(models_dir: &Path, executable: Option<&Path>) -> Result<Self> {
        let preference = std::env::var("MCP_NANO_DEVICE").unwrap_or_default();
        let (devices, reason) = Self::embedding_devices(&preference);
        let (dense, cpu_reason) =
            Self::load_model("dense embedder", &devices, reason.clone(), |target| {
                let model = DenseEmbedder::load_with_worker(
                    &models_dir.join("arctic-embed-xs"),
                    target,
                    executable,
                )?;
                let vector = model.encode_query("Embedding capability check")?;
                anyhow::ensure!(
                    vector.iter().any(|v| *v != 0.0),
                    "empty or all-zero embedding"
                );
                Ok(model)
            })?;
        let (reranker, reranker_cpu_reason) =
            Self::load_model("reranker", &devices, reason, |target| {
                let model = Reranker::load_with_worker(
                    &models_dir.join("minilm-l6-v2"),
                    target,
                    executable,
                )?;
                let scores = model.rerank("capability check", &["test document"], 1)?;
                anyhow::ensure!(scores.len() == 1, "missing reranker result");
                Ok(model)
            })?;
        let device_mode = match devices.first() {
            Some(device) if !dense.device().is_gpu() => device.fallback_label(),
            _ => dense.device().label(),
        }
        .to_string();
        info!(
            "Inference ready: dense={device_mode}, reranker={}",
            reranker.device().label()
        );

        let mut state = Self {
            dense,
            reranker,
            bm25: Bm25Embedder::new(),
            device_mode,
            cpu_reason,
            reranker_cpu_reason,
        };
        state.on_device_change(Arc::new(|| {}));
        Ok(state)
    }

    pub(crate) fn on_device_change(&mut self, notify: Arc<dyn Fn() + Send + Sync>) {
        self.dense.enable_fallback(notify.clone());
        self.reranker.enable_fallback(notify);
    }

    fn load_model<T>(
        role: &str,
        devices: &[InferenceDevice],
        reason: Option<String>,
        load: impl Fn(InferenceDevice) -> Result<T>,
    ) -> Result<(T, Option<String>)> {
        let mut failures = Vec::new();
        for &device in devices {
            info!("Trying {role} on {}", device.label());
            match load(device) {
                Ok(model) => return Ok((model, None)),
                Err(error) => {
                    tracing::warn!("{} {role} failed: {error:#}", device.label());
                    let cause = error.root_cause().to_string();
                    let summary = if let Some((_, detail)) = cause.split_once("CUDA failure ") {
                        format!(
                            "CUDA failure {}",
                            detail.split(';').next().unwrap_or("").trim()
                        )
                    } else if cause.contains("libonnxruntime_providers_cuda")
                        || cause.contains("onnxruntime_providers_cuda.dll")
                    {
                        "Check the CUDA provider, matching CUDA runtime and cuDNN libraries.".into()
                    } else if cause.len() > 240 {
                        "Initialization or inference failed. See the application log for details."
                            .into()
                    } else {
                        cause
                    };
                    failures.push(format!("{} {role}: {summary}", device.label()));
                }
            }
        }
        let reason = if failures.is_empty() {
            reason
        } else {
            Some(failures.join("; "))
        };
        let model = load(InferenceDevice::Cpu).with_context(|| {
            format!(
                "loading {role} on CPU after: {}",
                reason.as_deref().unwrap_or("CPU selection")
            )
        })?;
        Ok((model, reason))
    }

    pub fn device_mode(&self) -> &str {
        if self.dense.fallback_reason().is_some() {
            return "CPU (GPU fallback)";
        }
        &self.device_mode
    }

    pub fn model_statuses(&self) -> Vec<ModelStatusResponse> {
        vec![
            ModelStatusResponse {
                role: "Sparse".to_string(),
                model: "BM25".to_string(),
                device: "CPU".to_string(),
                cpu_reason: Some("BM25 is a CPU-based lexical scorer and does not use an inference execution provider.".to_string()),
            },
            ModelStatusResponse {
                role: "Dense".to_string(),
                model: "Snowflake Arctic Embed XS".to_string(),
                device: self.dense.device().label().to_string(),
                cpu_reason: self.dense.fallback_reason().map(str::to_owned).or_else(|| self.cpu_reason.clone()),
            },
            ModelStatusResponse {
                role: "Reranking".to_string(),
                model: "MS MARCO MiniLM L6 v2".to_string(),
                device: self.reranker.device().label().to_string(),
                cpu_reason: self.reranker.fallback_reason().map(str::to_owned).or_else(|| self.reranker_cpu_reason.clone()),
            },
        ]
    }

    fn embedding_devices(preference: &str) -> (Vec<InferenceDevice>, Option<String>) {
        let devices = match preference.trim().to_ascii_lowercase().as_str() {
            "cpu" => return (vec![], Some("CPU was requested by MCP_NANO_DEVICE.".into())),
            "cuda" => vec![InferenceDevice::Cuda],
            "directml" => vec![InferenceDevice::DirectMl],
            "" | "auto" | "gpu" => vec![
                #[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
                InferenceDevice::Cuda,
                #[cfg(all(feature = "directml", target_os = "windows"))]
                InferenceDevice::DirectMl,
            ],
            _ => {
                return (
                    vec![],
                    Some("Invalid MCP_NANO_DEVICE. Use auto, cpu, cuda or directml.".into()),
                )
            }
        };
        if devices.is_empty() {
            return (devices, Some("This build does not include a GPU execution provider for this operating system.".into()));
        }
        (devices, None)
    }

    /// Resolve the models directory without Tauri (checks `MCP_NANO_MODELS_DIR`,
    /// dev `src-tauri/resources/models/`, and executable-relative `models/`).
    pub fn default_models_dir() -> Result<PathBuf, String> {
        if let Some(dir) = std::env::var_os("MCP_NANO_MODELS_DIR") {
            return Ok(PathBuf::from(dir));
        }
        if cfg!(debug_assertions) {
            return Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/models"));
        }
        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current executable: {e}"))?;
        let dir = exe
            .parent()
            .ok_or_else(|| "current executable has no parent directory".to_string())?;
        for candidate in [dir.join("models"), dir.join("../lib/mcp-nano/models"), dir.join("resources/models")] {
            if candidate.is_dir() {
                return Ok(candidate);
            }
        }
        Ok(dir.join("models"))
    }

    /// Resolve the models directory from the app environment.
    /// Alias for [`Self::default_models_dir`].
    pub fn models_dir() -> Result<PathBuf, String> {
        Self::default_models_dir()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_failure_only_retries_the_affected_model() {
        for gpu in [InferenceDevice::Cuda, InferenceDevice::DirectMl] {
            let (dense, reason) = EmbedderState::load_model("dense", &[gpu], None, Ok).unwrap();
            assert_eq!(dense, gpu);
            assert_eq!(reason, None);
            let (reranker, reason) =
                EmbedderState::load_model("reranker", &[gpu], None, |device| {
                    anyhow::ensure!(!device.is_gpu(), "probe failed");
                    Ok(device)
                })
                .unwrap();
            assert_eq!(reranker, InferenceDevice::Cpu);
            assert!(reason.unwrap().contains("probe failed"));
        }
    }

    #[test]
    fn failed_cpu_retry_reports_both_errors() {
        let error =
            EmbedderState::load_model::<()>("dense", &[InferenceDevice::Cuda], None, |device| {
                anyhow::bail!("{} failed", device.label())
            })
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("CUDA (GPU) failed"));
        assert!(message.contains("CPU failed"));
    }

    #[test]
    fn device_preference_and_provider_order() {
        assert!(EmbedderState::embedding_devices(" CPU ").0.is_empty());
        assert_eq!(
            EmbedderState::embedding_devices("CUDA").0,
            [InferenceDevice::Cuda]
        );
        assert_eq!(
            EmbedderState::embedding_devices("DirectML").0,
            [InferenceDevice::DirectMl]
        );
        let (chosen, reason) = EmbedderState::load_model(
            "dense",
            &[InferenceDevice::Cuda, InferenceDevice::DirectMl],
            None,
            |device| {
                anyhow::ensure!(device != InferenceDevice::Cuda, "missing CUDA");
                Ok(device)
            },
        )
        .unwrap();
        assert_eq!(chosen, InferenceDevice::DirectMl);
        assert!(reason.is_none());
    }
}
