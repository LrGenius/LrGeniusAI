//! The public handle. Everything here is llama.cpp-free: it owns a channel to
//! the worker thread (see [`crate::worker`]) and nothing else, so it is `Send`,
//! `Sync`, cheap to clone behind an `Arc`, and safe to hold in `AppState`.

use std::path::PathBuf;
use std::thread::JoinHandle;

use tokio::sync::mpsc::{channel, Sender, UnboundedSender};
use tokio::sync::oneshot;

use crate::worker::{self, Job};
use crate::{LlamaError, RgbImage};

#[derive(Debug, Clone)]
pub struct LlamaEngineConfig {
    /// Path to the text model GGUF.
    pub model_path: PathBuf,
    /// Path to the multimodal projector GGUF. Without it the engine is
    /// text-only and any request carrying an image is rejected.
    pub mmproj_path: Option<PathBuf>,
    /// Total context window. llama.cpp divides it between the concurrently
    /// decoded sequences, so what one photo gets is `n_ctx / n_parallel`; the
    /// engine logs and reduces `n_parallel` rather than letting a decode run off
    /// the end of its share. [`EngineInfo::n_ctx_seq`] reports the result.
    pub n_ctx: u32,
    /// Sequences decoded concurrently. Sharing one pinned prefix across
    /// several sequences is what makes batching worth more than the sum of its
    /// parts — but each one costs a share of `n_ctx`.
    pub n_parallel: u32,
    /// Layers offloaded to the GPU. `u32::MAX` means "all", which is what you
    /// want on Metal and on a CUDA/Vulkan card with enough VRAM.
    pub n_gpu_layers: u32,
    pub n_threads: Option<i32>,
}

impl Default for LlamaEngineConfig {
    fn default() -> Self {
        LlamaEngineConfig {
            model_path: PathBuf::new(),
            mmproj_path: None,
            n_ctx: 8192,
            n_parallel: 1,
            n_gpu_layers: u32::MAX,
            n_threads: None,
        }
    }
}

/// What the engine settled on after inspecting the model, for `/v1/llm/status`
/// and for the logs.
#[derive(Debug, Clone, serde::Serialize)]
pub struct EngineInfo {
    pub model_path: String,
    pub mmproj_path: Option<String>,
    /// The whole KV cache, as llama.cpp allocated it.
    pub n_ctx: u32,
    /// What one photo actually gets: the cache is split per sequence, so this
    /// is `n_ctx / n_parallel` and it is the number every budget is measured
    /// against. Equal to `n_ctx` when one photo runs at a time.
    pub n_ctx_seq: u32,
    /// Effective value, which may be below the requested one — see `n_ctx`.
    pub n_parallel: u32,
    pub supports_vision: bool,
}

/// One photo's worth of work.
#[derive(Debug, Clone, Default)]
pub struct GenerationRequest {
    pub system_prompt: String,
    /// Run-constant. Identical values across requests let the engine skip
    /// re-evaluating this entirely.
    pub stable_prompt: String,
    /// Varies per photo; always re-evaluated.
    pub per_photo_prompt: String,
    pub image: Option<RgbImage>,
    /// JSON Schema to constrain decoding with. `None` decodes freely.
    pub schema: Option<serde_json::Value>,
    pub max_tokens: u32,
    pub temperature: f32,
}

/// One turn of a conversation. `role` is a chat-template role name:
/// `system`, `user` or `assistant`.
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: &'static str,
    pub text: String,
    /// Placed after the text, in order.
    pub images: Vec<RgbImage>,
}

/// A whole conversation, answered with one assistant turn.
#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    /// JSON Schema to constrain the answer with. `None` decodes freely.
    pub schema: Option<serde_json::Value>,
    pub max_tokens: u32,
    pub temperature: f32,
}

/// Why an answer ended. Decides what a caller tells the user when the text
/// cannot be used: raising Max Tokens helps an answer that ran out of tokens,
/// and is exactly the wrong advice for one that was looping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    /// The model ended the answer itself, with an end-of-turn token.
    #[default]
    Stop,
    /// The answer spent its whole budget: Max Tokens, or what was left of the
    /// photo's window when Max Tokens was clamped.
    Length,
    /// The photo's share of the context window filled up.
    ContextFull,
    /// Stopped early because the answer had started repeating itself; see
    /// `crate::repetition`.
    Repetition,
}

#[derive(Debug, Clone, Default)]
pub struct GenerationOutput {
    pub text: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// True when the pinned prefix was reused instead of re-evaluated. Surfaced
    /// so the speedup is visible in `--debug` logs rather than merely believed.
    pub prefix_reused: bool,
    pub finish: FinishReason,
}

pub struct LlamaEngine {
    tx: Sender<Job>,
    handle: Option<JoinHandle<()>>,
    info: EngineInfo,
}

impl LlamaEngine {
    /// Load a model and start its worker thread.
    ///
    /// Blocks until the model is resident, so call it from `spawn_blocking`.
    ///
    /// # Errors
    /// Propagates model/projector load failures.
    pub fn new(config: LlamaEngineConfig) -> Result<Self, LlamaError> {
        if !config.model_path.is_file() {
            return Err(LlamaError::ModelNotFound(
                config.model_path.display().to_string(),
            ));
        }
        if let Some(mmproj) = &config.mmproj_path {
            if !mmproj.is_file() {
                return Err(LlamaError::ModelNotFound(mmproj.display().to_string()));
            }
        }

        // An async channel, so a caller waits for the worker without holding
        // up a thread of the runtime: with a blocking send, a few requests
        // behind one long answer stopped every other route from answering.
        let (tx, rx) = channel::<Job>(1);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let worker_config = config.clone();
        let handle = std::thread::Builder::new()
            .name("lrg-llama".to_string())
            .spawn(move || worker::run(worker_config, rx, ready_tx))
            .map_err(|e| LlamaError::Load(format!("could not start worker thread: {e}")))?;

        // The worker reports the outcome of loading before serving anything.
        let info = match ready_rx.recv() {
            Ok(Ok(info)) => info,
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join();
                return Err(LlamaError::Load(
                    "worker thread exited before reporting readiness".to_string(),
                ));
            }
        };

        log::info!(
            "llama engine ready: model={} mmproj={} n_ctx={} n_ctx_per_photo={} n_parallel={} \
             vision={}",
            info.model_path,
            info.mmproj_path.as_deref().unwrap_or("none"),
            info.n_ctx,
            info.n_ctx_seq,
            info.n_parallel,
            info.supports_vision,
        );

        Ok(LlamaEngine {
            tx,
            handle: Some(handle),
            info,
        })
    }

    /// Whether the worker thread still takes requests. It is gone after a
    /// panic, and an engine without it must be loaded again.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        !self.tx.is_closed()
    }

    #[must_use]
    pub fn info(&self) -> &EngineInfo {
        &self.info
    }

    /// Generate for a batch of photos that share a stable prefix.
    ///
    /// The batch is the unit of prefix reuse *and* of parallel decoding, so
    /// prefer one call with N requests over N calls with one. Each entry gets
    /// its own `Result`: one photo failing to tokenize must not sink the rest
    /// of the batch.
    ///
    /// # Errors
    /// Returns `Err` only if the engine itself is gone; per-photo failures are
    /// reported inside the returned `Vec`.
    pub async fn generate(
        &self,
        requests: Vec<GenerationRequest>,
    ) -> Result<Vec<Result<GenerationOutput, LlamaError>>, LlamaError> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Job::Generate {
                requests,
                reply: reply_tx,
            })
            .await
            .map_err(|_| LlamaError::Shutdown)?;
        reply_rx.await.map_err(|_| LlamaError::Shutdown)
    }

    /// Answer a conversation, sending the text to `deltas` as it is decoded.
    ///
    /// The conversation runs in sequence 0 and evicts the pinned indexing
    /// prefix, so the next indexing batch evaluates its prefix again. Dropping
    /// the returned future stops the decode at the next token.
    ///
    /// # Errors
    /// Reports a prompt that does not fit the context window, a photo the
    /// model cannot take, a failed decode, or an engine that is gone.
    pub async fn chat(
        &self,
        request: ChatRequest,
        deltas: Option<UnboundedSender<String>>,
    ) -> Result<GenerationOutput, LlamaError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Job::Chat {
                request,
                deltas,
                reply: reply_tx,
            })
            .await
            .map_err(|_| LlamaError::Shutdown)?;
        reply_rx.await.map_err(|_| LlamaError::Shutdown)?
    }
}

impl Drop for LlamaEngine {
    fn drop(&mut self) {
        // Closing the channel is the shutdown signal; joining guarantees the
        // model and context are destroyed before we return, which matters
        // because the caller may be about to load a different model.
        let (tx, _) = channel(1);
        let tx = std::mem::replace(&mut self.tx, tx);
        drop(tx);
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                log::error!("llama worker thread panicked during shutdown");
            }
        }
    }
}
