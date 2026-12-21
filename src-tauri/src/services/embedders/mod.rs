pub mod bm25;
pub mod dense;
pub mod reranker;
pub mod traits;

#[cfg(all(feature = "cuda", any(target_os = "linux", target_os = "windows")))]
mod cuda_memory;
mod gpu_worker;

pub use bm25::Bm25Embedder;
pub use dense::{DenseEmbedder, InferenceDevice};
pub use gpu_worker::run_gpu_worker_if_requested;
pub(crate) use gpu_worker::GpuInferenceError;
pub use reranker::Reranker;
pub use traits::{EncodeDocuments, EncodeQuery, SparseEmbed, SparseVector};
