use std::path::Path;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use ort::inputs;
use tokenizers::Tokenizer;
use tracing::info;

use super::dense::{
    build_bert_input_tensors, build_session, clamp_text_for_tokenize, inference_run_error,
    load_tokenizer_with_truncation, read_model_config, InferenceDevice, ModelSession, MAX_SEQ_LEN,
};
use super::gpu_worker::ModelBackend;

/// Cross-encoder reranker wrapping an ONNX BERT sequence-classification model.
///
/// The bundled model is `cross-encoder/ms-marco-MiniLM-L6-v2`. For each
/// (query, document) pair we tokenize `[CLS] query [SEP] document [SEP]`,
/// run the ONNX graph, and read the relevance score from `logits`. The
/// MiniLM-L6-v2 checkpoint is a single-output regression cross-encoder
/// (logits shape `[batch, 1]`); for 2-class checkpoints we take `logits[1]`.
///
/// Sequences are truncated to [`MAX_SEQ_LEN`] (512) — without this, long
/// codebase chunks (e.g. minified JS) allocate multi‑GB tensors and OOM.
pub struct Reranker {
    backend: ModelBackend<RerankerModel>,
    device: InferenceDevice,
}

pub(super) struct RerankerModel {
    session: ModelSession,
    tokenizer: Tokenizer,
    device: InferenceDevice,
}

impl Reranker {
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
        let backend = if device.is_gpu() {
            ModelBackend::gpu(executable, model_dir, "reranker", device)?
        } else {
            ModelBackend::Local(RerankerModel::load(model_dir, device)?)
        };
        Ok(Self { backend, device })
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

    /// Score each (query, document) pair. Returns one f32 per document,
    /// higher = more relevant. `batch_size` controls how many pairs are
    /// forwarded through the encoder at once.
    pub fn rerank(&self, query: &str, documents: &[&str], batch_size: usize) -> Result<Vec<f32>> {
        if documents.is_empty() {
            return Ok(Vec::new());
        }
        self.backend.infer(
            (query, documents, batch_size),
            RerankerModel::load,
            |model| model.rerank(query, documents, batch_size),
        )
    }
}

impl RerankerModel {
    pub(super) fn load(model_dir: &Path, device: InferenceDevice) -> Result<Self> {
        let weights = model_dir.join("model.onnx");
        let tokenizer_path = model_dir.join("tokenizer.json");

        let tokenizer = load_tokenizer_with_truncation(&tokenizer_path)?;

        let (hidden_size, num_heads) = read_model_config(&model_dir.join("config.json"));
        let session = build_session(&weights, device, hidden_size, num_heads)
            .with_context(|| format!("loading ONNX session {}", weights.display()))?;

        Ok(Self {
            session,
            tokenizer,
            device,
        })
    }

    pub(super) fn rerank(
        &self,
        query: &str,
        documents: &[impl AsRef<str>],
        batch_size: usize,
    ) -> Result<Vec<f32>> {
        let query_clipped = clamp_text_for_tokenize(query);
        let pair_texts: Vec<String> = documents
            .iter()
            .map(|d| clamp_text_for_tokenize(d.as_ref()))
            .collect();
        let total_batches = pair_texts.len().div_ceil(batch_size.max(1));
        info!(
            "reranker start device={} docs={} batch_size={} batches={}",
            self.device.label(),
            documents.len(),
            batch_size.max(1),
            total_batches
        );

        let mut scores = Vec::with_capacity(documents.len());
        let mut batch_idx = 0usize;
        for chunk in pair_texts.chunks(batch_size.max(1)) {
            batch_idx += 1;
            let tok_start = Instant::now();
            let mut encodings = Vec::with_capacity(chunk.len());
            for doc in chunk {
                let pair = self
                    .tokenizer
                    .encode((query_clipped.as_str(), doc.as_str()), true)
                    .map_err(|e| anyhow!("tokenizer encode_pair failed: {e}"))?;
                encodings.push(pair);
            }
            let seq_len = encodings
                .iter()
                .map(|e| e.get_ids().len().min(MAX_SEQ_LEN))
                .max()
                .unwrap_or(0)
                .min(MAX_SEQ_LEN);
            if seq_len == 0 {
                scores.extend(std::iter::repeat_n(0.0, chunk.len()));
                continue;
            }
            let batch = encodings.len();
            let (input_ids, attention_mask, token_type_ids) =
                build_bert_input_tensors(&encodings, seq_len)?;
            let tokenize_ms = tok_start.elapsed().as_millis();

            let mut session = self.session.lock_for_batch(batch, seq_len)?;
            let run_start = Instant::now();
            let outputs = session
                .run(inputs! {
                    "input_ids" => input_ids,
                    "attention_mask" => attention_mask,
                    "token_type_ids" => token_type_ids,
                })
                .map_err(|error| inference_run_error(self.device, error))?;
            info!(
                "reranker ORT run device={} batch={batch_idx}/{total_batches} size={batch} seq_len={seq_len} tokenize_ms={tokenize_ms} run_ms={}",
                self.device.label(),
                run_start.elapsed().as_millis()
            );

            let (out_shape, logits) = outputs
                .get("logits")
                .context("missing logits output")?
                .try_extract_tensor::<f32>()?;
            let num_labels = match &out_shape[..] {
                [n] | [n, 1] if *n == batch as i64 => 1,
                [n, 2] if *n == batch as i64 => 2,
                _ => anyhow::bail!("unexpected reranker logits shape {out_shape:?}"),
            };
            for row in logits.chunks_exact(num_labels) {
                let score = row[num_labels - 1];
                anyhow::ensure!(score.is_finite(), "non-finite reranker score");
                scores.push(score);
            }
        }
        Ok(scores)
    }
}
