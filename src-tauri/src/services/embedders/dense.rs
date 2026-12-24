use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use ort::inputs;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{Tokenizer, TruncationParams, TruncationStrategy};
use tracing::debug;

use super::gpu_worker::ModelBackend;
use super::traits::{EncodeDocuments, EncodeQuery};

#[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
use super::cuda_memory::CudaMemory;

/// BERT / MiniLM positional limit used by the bundled ONNX models.
pub(crate) const MAX_SEQ_LEN: usize = 512;
/// Cap text fed to the HF tokenizer. Aligned with MAX_CHUNK_CHARS so chunks
/// within the ingestion budget aren't silently char-clipped before tokenization.
pub(crate) const MAX_TOKENIZE_CHARS: usize = 6_000;
/// Required query-only prefix for `Snowflake/snowflake-arctic-embed-xs`.
pub(crate) const ARCTIC_QUERY_INSTRUCTION: &str =
    "Represent this sentence for searching relevant passages: ";

pub(crate) fn clamp_text_for_tokenize(text: &str) -> String {
    if text.chars().count() <= MAX_TOKENIZE_CHARS {
        return text.to_string();
    }
    text.chars().take(MAX_TOKENIZE_CHARS).collect()
}

/// Dense text embedder wrapping an ONNX BERT model via ONNX Runtime.
///
/// Loads `model.onnx` and `tokenizer.json`. Forward pass produces token-level
/// hidden states (`last_hidden_state`); we take the CLS token
/// (`last_hidden_state[:, 0, :]`) and L2-normalize to match
/// `Snowflake/snowflake-arctic-embed-xs` (384-dim, 22M params).
pub struct DenseEmbedder {
    backend: ModelBackend<DenseModel>,
    dim: usize,
    device: InferenceDevice,
    /// Optional instruction prepended to queries (Snowflake/arctic-embed
    /// convention). Empty for models that don't use query prefixes.
    query_instruction: String,
}

pub(super) struct DenseModel {
    session: ModelSession,
    tokenizer: Tokenizer,
    dim: usize,
    device: InferenceDevice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceDevice {
    Cpu,
    Cuda,
    DirectMl,
}

impl InferenceDevice {
    pub fn is_gpu(self) -> bool {
        matches!(self, Self::Cuda | Self::DirectMl)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Cuda => "CUDA (GPU)",
            Self::DirectMl => "DirectML (GPU)",
        }
    }

    pub fn fallback_label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Cuda => "CPU (CUDA fallback)",
            Self::DirectMl => "CPU (DirectML fallback)",
        }
    }
}

impl DenseEmbedder {
    /// Load the dense embedder from a directory containing `model.onnx` and
    /// `tokenizer.json`.
    pub fn load(model_dir: &Path) -> Result<Self> {
        Self::load_with_device(model_dir, InferenceDevice::Cpu)
    }

    pub fn load_with_device(model_dir: &Path, device: InferenceDevice) -> Result<Self> {
        Self::load_with_worker(model_dir, device, None)
    }

    pub(crate) fn load_with_worker(
        model_dir: &Path,
        device: InferenceDevice,
        executable: Option<&Path>,
    ) -> Result<Self> {
        let (dim, heads) = read_model_config(&model_dir.join("config.json"));
        let backend = if device.is_gpu() {
            ModelBackend::gpu(executable, model_dir, "dense", device)?
        } else {
            ModelBackend::Local(DenseModel::load_with_config(model_dir, device, dim, heads)?)
        };

        Ok(Self {
            backend,
            dim,
            device,
            query_instruction: ARCTIC_QUERY_INSTRUCTION.to_string(),
        })
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn device(&self) -> InferenceDevice {
        if self.fallback_reason().is_some() {
            InferenceDevice::Cpu
        } else {
            self.device
        }
    }

    pub(crate) fn fallback_reason(&self) -> Option<&str> {
        self.backend.reason()
    }

    pub(crate) fn enable_fallback(&mut self, notify: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.backend.enable_fallback(notify);
    }
}

impl DenseModel {
    pub(super) fn load(model_dir: &Path, device: InferenceDevice) -> Result<Self> {
        let (dim, heads) = read_model_config(&model_dir.join("config.json"));
        Self::load_with_config(model_dir, device, dim, heads)
    }

    fn load_with_config(
        model_dir: &Path,
        device: InferenceDevice,
        dim: usize,
        heads: usize,
    ) -> Result<Self> {
        let weights = model_dir.join("model.onnx");
        let tokenizer = load_tokenizer_with_truncation(&model_dir.join("tokenizer.json"))?;
        let session = build_session(&weights, device, dim, heads)
            .with_context(|| format!("loading ONNX session {}", weights.display()))?;
        Ok(Self {
            session,
            tokenizer,
            dim,
            device,
        })
    }

    fn encode_batch(&self, texts: &[impl AsRef<str>]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let clipped: Vec<String> = texts
            .iter()
            .map(|t| clamp_text_for_tokenize(t.as_ref()))
            .collect();
        let encodings = self
            .tokenizer
            .encode_batch(clipped, true)
            .map_err(|e| anyhow!("tokenizer encode failed: {e}"))?;

        let seq_len = encodings
            .iter()
            .map(|e| e.get_ids().len().min(MAX_SEQ_LEN))
            .max()
            .unwrap_or(0)
            .clamp(1, MAX_SEQ_LEN);
        let batch = encodings.len();

        let (input_ids, attention_mask_t, token_type_ids) =
            build_bert_input_tensors(&encodings, seq_len)?;

        let mut session = self.session.lock_for_batch(batch, seq_len)?;
        let run_start = Instant::now();
        let outputs = session
            .run(inputs! {
                "input_ids" => input_ids,
                "attention_mask" => attention_mask_t,
                "token_type_ids" => token_type_ids,
            })
            .map_err(|error| inference_run_error(self.device, error))?;
        debug!(
            "dense ORT run device={} batch={batch} seq_len={seq_len} elapsed_ms={}",
            self.device.label(),
            run_start.elapsed().as_millis()
        );

        let (out_shape, hidden) = outputs
            .get("last_hidden_state")
            .context("missing last_hidden_state output")?
            .try_extract_tensor::<f32>()?;
        let hidden_dim = self.dim;
        anyhow::ensure!(
            hidden_dim > 0 && out_shape[..] == [batch as i64, seq_len as i64, hidden_dim as i64],
            "unexpected last_hidden_state shape {out_shape:?}"
        );

        // CLS-token pooling (`last_hidden_state[:, 0, :]`) + L2 normalization,
        // matching the `Snowflake/snowflake-arctic-embed-xs` model contract.
        let mut pooled = Vec::with_capacity(batch);
        for b in 0..batch {
            let base = b * seq_len * hidden_dim;
            let mut vec = hidden[base..base + hidden_dim].to_vec();
            anyhow::ensure!(
                vec.iter().all(|v| v.is_finite()),
                "non-finite dense embedding"
            );
            let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
            if norm > 0.0 && norm.is_finite() {
                for v in &mut vec {
                    *v /= norm;
                }
            }
            pooled.push(vec);
        }
        Ok(pooled)
    }

    pub(super) fn encode(
        &self,
        texts: &[impl AsRef<str>],
        batch_size: usize,
    ) -> Result<Vec<Vec<f32>>> {
        let mut out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(batch_size.max(1)) {
            out.extend(self.encode_batch(chunk)?);
        }
        Ok(out)
    }
}

impl EncodeQuery for DenseEmbedder {
    fn encode_query(&self, query: &str) -> Result<Vec<f32>> {
        let text = if self.query_instruction.is_empty() {
            query.to_string()
        } else {
            format!("{}{}", self.query_instruction, query)
        };
        let mut vecs = self.encode_documents(&[&text], 1)?;
        vecs.pop()
            .ok_or_else(|| anyhow!("dense embedder returned no vector for query"))
    }

    fn dim(&self) -> usize {
        self.dim
    }
}

impl EncodeDocuments for DenseEmbedder {
    fn encode_documents(&self, documents: &[&str], batch_size: usize) -> Result<Vec<Vec<f32>>> {
        if documents.is_empty() {
            return Ok(Vec::new());
        }
        let vecs = self
            .backend
            .infer((documents, batch_size), DenseModel::load, |model| {
                model.encode(documents, batch_size)
            })?;
        anyhow::ensure!(
            vecs.len() == documents.len(),
            "dense embedder returned {} vectors for {} documents",
            vecs.len(),
            documents.len()
        );
        Ok(vecs)
    }
}

/// Zero-pad a batch of encodings to `seq_len` and build the three BERT
/// input tensors.
pub(crate) type BertInputTensors = (Tensor<i64>, Tensor<i64>, Tensor<i64>);

pub(crate) fn build_bert_input_tensors(
    encodings: &[tokenizers::Encoding],
    seq_len: usize,
) -> Result<BertInputTensors> {
    let batch = encodings.len();
    let mut input_ids = Vec::with_capacity(batch * seq_len);
    let mut attention_mask = Vec::with_capacity(batch * seq_len);
    let mut token_type_ids = Vec::with_capacity(batch * seq_len);
    for enc in encodings {
        let ids = enc.get_ids();
        let mask = enc.get_attention_mask();
        let type_ids = enc.get_type_ids();
        let n = ids.len().min(seq_len);
        for i in 0..seq_len {
            if i < n {
                input_ids.push(ids[i] as i64);
                attention_mask.push(if i < mask.len() { mask[i] as i64 } else { 1 });
                token_type_ids.push(if i < type_ids.len() {
                    type_ids[i] as i64
                } else {
                    0
                });
            } else {
                input_ids.push(0);
                attention_mask.push(0);
                token_type_ids.push(0);
            }
        }
    }

    let shape = vec![batch as i64, seq_len as i64];
    let input_ids = Tensor::from_array((shape.clone(), input_ids))?;
    let attention_mask_t = Tensor::from_array((shape.clone(), attention_mask))?;
    let token_type_ids = Tensor::from_array((shape, token_type_ids))?;
    Ok((input_ids, attention_mask_t, token_type_ids))
}

pub(super) struct ModelSession {
    session: Mutex<Session>,
    #[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
    cuda_memory: Option<CudaMemory>,
}

impl ModelSession {
    pub(super) fn lock_for_batch(
        &self,
        _batch: usize,
        _seq_len: usize,
    ) -> Result<MutexGuard<'_, Session>> {
        let session = self
            .session
            .lock()
            .map_err(|_| anyhow!("ONNX session lock poisoned"))?;
        #[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
        if let Some(memory) = &self.cuda_memory {
            memory.check_batch(_batch, _seq_len)?;
        }
        Ok(session)
    }
}

pub(super) fn inference_run_error(device: InferenceDevice, error: ort::Error) -> anyhow::Error {
    if !device.is_gpu() {
        return error.into();
    }
    let message = error.to_string().to_ascii_lowercase();
    if [
        "failed to allocate",
        "out of memory",
        "out_of_memory",
        "e_outofmemory",
        "0x8007000e",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
    {
        return anyhow::Error::from(error).context(format!(
            "{} could not allocate GPU memory. Free GPU memory and retry, or start MCP Nano with MCP_NANO_DEVICE=cpu.",
            device.label()
        ));
    }
    anyhow::Error::from(error).context(format!("{} inference failed", device.label()))
}

pub(super) fn build_session(
    model_path: &Path,
    device: InferenceDevice,
    hidden_size: usize,
    num_attention_heads: usize,
) -> Result<ModelSession> {
    let _ = (hidden_size, num_attention_heads);
    // Use most of the machine for CPU EP; GPU EP ignores this for the heavy
    // kernels but still benefits tokenizer/pre/post on the host.
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 24);

    let map_ort = |err: ort::Error| anyhow!("onnx runtime error: {err}");

    let builder = Session::builder()
        .map_err(map_ort)?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow!("setting graph optimization level: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| anyhow!("setting intra threads: {e}"))?;

    #[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
    let mut cuda_memory = None;
    let mut builder = match device {
        InferenceDevice::Cuda => {
            #[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
            {
                let id = gpu_device_id()?.unwrap_or(0);
                cuda_memory = Some(CudaMemory::new(id, hidden_size, num_attention_heads)?);
                let cuda = ort::ep::CUDA::default()
                    .with_device_id(id)
                    .with_arena_extend_strategy(ort::ep::ArenaExtendStrategy::SameAsRequested);
                builder
                    .with_execution_providers([cuda.build().error_on_failure()])
                    .map_err(|e| anyhow!("registering CUDA execution provider: {e}"))?
            }
            #[cfg(not(all(feature = "cuda", any(target_os = "linux", target_os = "windows"))))]
            {
                let _ = builder;
                return Err(anyhow!(
                    "CUDA requested but this build does not include the ORT CUDA EP"
                ));
            }
        }
        InferenceDevice::DirectMl => {
            #[cfg(all(feature = "directml", target_os = "windows"))]
            {
                let mut dml = ort::ep::DirectML::default().with_performance_preference(
                    ort::ep::directml::PerformancePreference::HighPerformance,
                );
                if let Some(id) = gpu_device_id()? {
                    dml = dml.with_device_id(id);
                }
                builder
                    .with_memory_pattern(false)
                    .map_err(|e| anyhow!("disabling DirectML memory patterns: {e}"))?
                    .with_parallel_execution(false)
                    .map_err(|e| anyhow!("enabling sequential DirectML execution: {e}"))?
                    .with_execution_providers([dml.build().error_on_failure()])
                    .map_err(|e| anyhow!("registering DirectML execution provider: {e}"))?
            }
            #[cfg(not(all(feature = "directml", target_os = "windows")))]
            {
                let _ = builder;
                return Err(anyhow!(
                    "DirectML requested but this build does not include the ORT DirectML EP (Windows only)"
                ));
            }
        }
        InferenceDevice::Cpu => builder,
    };

    let profile = if device.is_gpu() {
        let dir = tempfile::tempdir().context("creating ONNX probe directory")?;
        builder = builder
            .with_profiling(dir.path().join("probe"))
            .map_err(|e| anyhow!("enabling ONNX probe profiling: {e}"))?;
        Some(dir)
    } else {
        None
    };
    let mut session = builder
        .commit_from_file(model_path)
        .map_err(|e| anyhow!("commit ONNX model {}: {e}", model_path.display()))?;
    if let Some(_dir) = profile {
        verify_gpu_assignment(&mut session, device)?;
    }
    Ok(ModelSession {
        session: Mutex::new(session),
        #[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
        cuda_memory,
    })
}

#[cfg(any(
    all(feature = "cuda", any(target_os = "linux", target_os = "windows")),
    all(feature = "directml", target_os = "windows")
))]
fn gpu_device_id() -> Result<Option<i32>> {
    std::env::var("MCP_NANO_GPU_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| {
            v.trim()
                .parse::<i32>()
                .ok()
                .filter(|id| *id >= 0)
                .context("MCP_NANO_GPU_ID must be a nonnegative adapter index")
        })
        .transpose()
}

fn verify_gpu_assignment(session: &mut Session, device: InferenceDevice) -> Result<()> {
    use ort::ep::ExecutionProvider;
    let expected = match device {
        InferenceDevice::Cuda => ort::ep::CUDA::default().name(),
        InferenceDevice::DirectMl => ort::ep::DirectML::default().name(),
        InferenceDevice::Cpu => return Ok(()),
    };
    session.run(inputs! {
        "input_ids" => Tensor::from_array(([1, 3], vec![101_i64, 100, 102]))?,
        "attention_mask" => Tensor::from_array(([1, 3], vec![1_i64; 3]))?,
        "token_type_ids" => Tensor::from_array(([1, 3], vec![0_i64; 3]))?,
    })?;
    let path = session.end_profiling()?;
    let events: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(path)?)?;
    let kernels = events
        .iter()
        .filter(|event| {
            let args = &event["args"];
            args["provider"] == expected
                && !args["op_name"]
                    .as_str()
                    .is_some_and(|op| op.starts_with("Memcpy"))
        })
        .count();
    anyhow::ensure!(kernels > 0, "ONNX ran no compute kernels on {expected}");
    tracing::info!("ONNX probe ran {kernels} kernels on {expected}");
    Ok(())
}

pub(super) fn read_model_config(config_path: &Path) -> (usize, usize) {
    let parsed: Option<serde_json::Value> = std::fs::read_to_string(config_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let hidden = parsed
        .as_ref()
        .and_then(|v| v.get("hidden_size"))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n > 0)
        .unwrap_or(384);
    let heads = parsed
        .as_ref()
        .and_then(|v| v.get("num_attention_heads"))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n > 0)
        .unwrap_or(12);
    (hidden, heads)
}

pub(crate) fn load_tokenizer_with_truncation(tokenizer_path: &Path) -> Result<Tokenizer> {
    let mut tokenizer = Tokenizer::from_file(tokenizer_path)
        .map_err(|e| anyhow!("failed to load tokenizer {}: {e}", tokenizer_path.display()))?;
    tokenizer
        .with_truncation(Some(TruncationParams {
            max_length: MAX_SEQ_LEN,
            strategy: TruncationStrategy::LongestFirst,
            stride: 0,
            ..Default::default()
        }))
        .map_err(|e| anyhow!("failed to set tokenizer truncation: {e}"))?;
    Ok(tokenizer)
}
