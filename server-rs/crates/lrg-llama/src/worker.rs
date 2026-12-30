//! The worker thread: owns the model, the mtmd projector and the context, and
//! is the only place llama.cpp is ever touched.
//!
//! # The prefix cache
//!
//! Sequence 0 holds the evaluated run-constant prefix (`system_prompt` +
//! `stable_prompt`, rendered through the model's chat template). Photo `i` gets
//! sequence `i`, so the *first* photo of a batch shares sequence 0 with the
//! prefix and the others are seeded from it with `kv_cache_seq_cp(0, i, ..)`
//! before anyone appends a tail. Afterwards each tail is dropped with
//! `kv_cache_seq_rm(i, prefix_len, ..)` while the prefix in sequence 0 survives
//! for the next batch.
//!
//! Sequence 0 is shared rather than reserved because a sequence is not free:
//! llama.cpp splits the KV cache per sequence unless `kv_unified` is set, which
//! `llama-cpp-2` does not expose, so every sequence costs each photo a share of
//! the context window (see [`ctx_per_seq`]). Reserving one for the prefix cost
//! the single-photo default half of its window.
//!
//! The copy is metadata in a unified cache and a stream copy otherwise; either
//! way it beats re-evaluating the prefix, and either way it has to happen while
//! sequence 0 still holds nothing but the prefix.
//!
//! The split is derived, not assumed: the prompt is rendered once through the
//! model's chat template and then cut immediately after the run-constant text
//! (see [`WorkerState::split_render`]). A template whose output does not
//! contain that text verbatim simply falls back to evaluating the whole prompt
//! per photo, so an unusual template costs speed but never correctness.
//!
//! # A conversation
//!
//! A chat turn takes sequence 0 over and leaves its prompt and answer there;
//! the next turn keeps what it shares with them and evaluates only the rest
//! (see [`WorkerState::chat`]). An indexing batch takes sequence 0 back for its
//! prefix.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;
use std::sync::mpsc::Sender;

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{AddBos, LlamaChatMessage, LlamaChatTemplate, LlamaModel};
use llama_cpp_2::mtmd::{
    mtmd_default_marker, MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputChunkType,
    MtmdInputChunks, MtmdInputText,
};
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::LlamaToken;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::device;
use crate::engine::{
    ChatMessage, ChatRequest, EngineInfo, FinishReason, GenerationOutput, GenerationRequest,
    LlamaEngineConfig,
};
use crate::prompt_format::{self, render_gemma4, PromptFormat, Turn};
use crate::repetition::RepetitionGuard;
use crate::LlamaError;

pub(crate) enum Job {
    Generate {
        requests: Vec<GenerationRequest>,
        reply: oneshot::Sender<Vec<Result<GenerationOutput, LlamaError>>>,
    },
    Chat {
        request: ChatRequest,
        deltas: Option<UnboundedSender<String>>,
        reply: oneshot::Sender<Result<GenerationOutput, LlamaError>>,
    },
}

/// Sequence 0 holds the pinned prefix, and is also the first photo's sequence.
const PREFIX_SEQ: i32 = 0;

/// The smallest per-photo window worth loading with. Below this a run cannot
/// fit a realistic prompt plus its answer, so `n_parallel` is reduced instead —
/// slower, but it produces results rather than `NoKvCacheSlot`.
const MIN_CTX_PER_SEQ: u32 = 4096;

/// The smallest answer a photo is given room for. Max Tokens is clamped down
/// to what is left of the photo's window after its prompt, but below this a
/// keyword list and a caption are cut off mid-JSON, so the photo is refused
/// before any decode instead. A successful answer runs to roughly 45–350
/// tokens.
const MIN_OUTPUT_TOKENS: u32 = 256;

/// Positions kept free past the answer when Max Tokens is clamped, so the
/// clamped budget never runs the sequence right up to the end of its window.
const OUTPUT_SAFETY_MARGIN: u32 = 8;

struct PinnedPrefix {
    hash: u64,
    len: i32,
}

/// One piece of what a conversation left in sequence 0.
#[derive(Debug, Clone, PartialEq)]
enum Held {
    Token(LlamaToken),
    /// An image chunk, known by the hash of its pixels (the bitmap's id), and
    /// the positions it takes — not always its token count (M-RoPE).
    Image {
        id: String,
        positions: i32,
    },
}

impl Held {
    fn positions(&self) -> i32 {
        match self {
            Held::Token(_) => 1,
            Held::Image { positions, .. } => *positions,
        }
    }
}

/// How much of the next prompt sequence 0 already holds: the number of
/// leading items `next` shares with `held`, and the positions they take.
///
/// At least the last item of `next` is left to evaluate, since sampling reads
/// its logits. A prompt always ends in text (the template's opening of the
/// answer), so what is left starts with a token.
fn shared_prefix(held: &[Held], next: &[Held]) -> (usize, i32) {
    let mut n = held.iter().zip(next).take_while(|(a, b)| a == b).count();
    if n == next.len() {
        n = n.saturating_sub(1);
    }
    (n, next[..n].iter().map(Held::positions).sum())
}

/// The prefix a whole chunk shares, already evaluated into sequence 0 and
/// copied into the chunk's other sequences.
struct ChunkPrefix {
    text: String,
    len: i32,
}

/// The window one sequence actually gets.
///
/// llama.cpp splits the KV cache per sequence unless `kv_unified` is set, and
/// `llama-cpp-2` exposes no way to set it, so llama.cpp's default (off) applies:
///
/// ```text
/// n_ctx_seq = kv_unified ? n_ctx : GGML_PAD(n_ctx / n_seq_max, 256)
/// ```
///
/// llama.cpp pads *up*; this rounds *down* to the same boundary, so the budget
/// handed to a photo can never exceed what the cache holds. Budgeting against
/// the undivided `n_ctx` is what produced `Decode Error 1: NoKvCacheSlot`
/// minutes into a run instead of an actionable error before it.
fn ctx_per_seq(n_ctx: u32, n_seq_max: u32) -> u32 {
    if n_seq_max <= 1 {
        return n_ctx;
    }
    (n_ctx / n_seq_max) & !255
}

/// Why the context llama.cpp allocated is not the one that was asked for, or
/// `None` when it is.
///
/// Nothing caps the context deliberately: the size the request names is the
/// size requested. But a mismatch must never be silent (issue #490 was a
/// context size that never arrived, and the log gave no hint), so whatever the
/// cause, it is named.
fn context_size_note(requested: u32, effective: u32, n_ctx_train: u32) -> Option<String> {
    let mut notes = Vec::new();
    if effective < requested {
        notes.push(format!(
            "requested n_ctx={requested}, effective n_ctx={effective} because llama.cpp \
             allocated less than was asked for"
        ));
    } else if effective > requested {
        notes.push(format!(
            "requested n_ctx={requested}, effective n_ctx={effective} because llama.cpp \
             rounds the context up to its block size"
        ));
    }
    if n_ctx_train > 0 && effective > n_ctx_train {
        notes.push(format!(
            "n_ctx={effective} is more than the {n_ctx_train} tokens this model was trained \
             on; answers may degrade past that point"
        ));
    }
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// Reduce `n_parallel` until each sequence still gets a usable window.
///
/// This is the behaviour the plugin's settings dialog and the wiki have always
/// described; it did not exist, and the context was quietly overrun instead.
fn parallel_that_fits(n_ctx: u32, requested: u32) -> u32 {
    requested.max(1).min((n_ctx / MIN_CTX_PER_SEQ).max(1))
}

pub(crate) fn run(
    config: LlamaEngineConfig,
    mut rx: tokio::sync::mpsc::Receiver<Job>,
    ready: Sender<Result<EngineInfo, LlamaError>>,
) {
    let backend = match LlamaBackend::init() {
        Ok(b) => b,
        Err(e) => {
            let _ = ready.send(Err(LlamaError::Load(format!(
                "llama backend init failed: {e}"
            ))));
            return;
        }
    };

    // Pick one GPU explicitly rather than letting llama.cpp split the model
    // across every registered device — on a laptop that means splitting it
    // between the discrete card and the integrated one. See
    // `device::select_gpu`.
    let mut model_params = LlamaModelParams::default().with_n_gpu_layers(config.n_gpu_layers);
    let devices = device::available();
    if let Some(gpu) = device::select_gpu(&devices) {
        log::info!(
            "llama: using {} via {} ({} MiB VRAM), out of {} registered device(s)",
            gpu.description,
            gpu.backend,
            gpu.memory_total / (1024 * 1024),
            devices.len()
        );
        match model_params.with_devices(&[gpu.index]) {
            Ok(p) => model_params = p,
            Err(e) => {
                // Not fatal: llama.cpp's own device choice is still workable,
                // it just may be the slower duplicate.
                log::warn!("llama: could not pin device {}: {e}", gpu.index);
                model_params = LlamaModelParams::default().with_n_gpu_layers(config.n_gpu_layers);
            }
        }
    } else {
        log::info!("llama: no GPU backend registered, running on CPU");
    }

    let model = match LlamaModel::load_from_file(&backend, &config.model_path, &model_params) {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(LlamaError::Load(format!(
                "{}: {e}",
                config.model_path.display()
            ))));
            return;
        }
    };

    // One sequence per concurrently decoded photo; the first photo shares
    // sequence 0 with the pinned prefix rather than the prefix reserving one of
    // its own. See the module docs.
    let n_parallel = parallel_that_fits(config.n_ctx, config.n_parallel);
    if n_parallel < config.n_parallel.max(1) {
        log::warn!(
            "llama: {} photos in parallel would leave each one under {MIN_CTX_PER_SEQ} tokens of \
             the {}-token context; using {n_parallel} instead. Raise the context size to run more \
             photos at once.",
            config.n_parallel.max(1),
            config.n_ctx,
        );
    }
    let n_seq_max = n_parallel;
    let mut ctx_params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(config.n_ctx))
        .with_n_batch(config.n_ctx.min(2048))
        .with_n_seq_max(n_seq_max);
    if let Some(threads) = config.n_threads {
        ctx_params = ctx_params
            .with_n_threads(threads)
            .with_n_threads_batch(threads);
    }

    let mut ctx = match model.new_context(&backend, ctx_params) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(LlamaError::Load(format!(
                "context creation failed: {e}"
            ))));
            return;
        }
    };

    let mtmd = match &config.mmproj_path {
        Some(path) => {
            let params = MtmdContextParams {
                use_gpu: config.n_gpu_layers > 0,
                print_timings: false,
                n_threads: config.n_threads.unwrap_or(4),
                media_marker: std::ffi::CString::new(mtmd_default_marker())
                    .expect("the mtmd marker never contains NUL"),
                ..Default::default()
            };
            match MtmdContext::init_from_file(&path.to_string_lossy(), &model, &params) {
                Ok(m) => Some(m),
                Err(e) => {
                    let _ = ready.send(Err(LlamaError::Load(format!("{}: {e}", path.display()))));
                    return;
                }
            }
        }
        None => None,
    };

    let supports_vision = mtmd.as_ref().is_some_and(MtmdContext::support_vision);
    let prompt_format = prompt_format::resolve(&model);
    if matches!(prompt_format, PromptFormat::Plain) {
        log::warn!(
            "{} has no chat template llama.cpp can apply; falling back to plain concatenation, \
             which usually degrades instruction following",
            config.model_path.display()
        );
    }

    // Walking the whole vocabulary costs hundreds of milliseconds, so build it
    // once and reuse it for every grammar and every request.
    let tok_env = LlamaSampler::llguidance_tok_env(&model);

    // Ask the context, not the config: llama.cpp pads `n_ctx` up.
    if let Some(note) = context_size_note(config.n_ctx, ctx.n_ctx(), model.n_ctx_train()) {
        log::warn!("{note}");
    }
    let n_ctx_seq = ctx_per_seq(ctx.n_ctx(), n_seq_max);
    let info = EngineInfo {
        model_path: config.model_path.display().to_string(),
        mmproj_path: config.mmproj_path.as_ref().map(|p| p.display().to_string()),
        n_ctx: ctx.n_ctx(),
        n_ctx_seq,
        n_parallel,
        supports_vision,
    };
    if ready.send(Ok(info)).is_err() {
        return;
    }

    let mut state = WorkerState {
        model: &model,
        mtmd: mtmd.as_ref(),
        prompt_format,
        tok_env,
        prefix: None,
        conversation: None,
        n_parallel,
        n_ctx_seq: i32::try_from(n_ctx_seq).unwrap_or(i32::MAX),
        clamp_reported: None,
    };

    // `recv` fails once the engine handle is dropped: that is the shutdown signal.
    while let Some(job) = rx.blocking_recv() {
        match job {
            Job::Generate { requests, reply } => {
                // Indexing takes sequence 0 over for its own prefix.
                state.conversation = None;
                let results = state.generate_batch(&mut ctx, &requests);
                let _ = reply.send(results);
            }
            Job::Chat {
                request,
                deltas,
                reply,
            } => {
                // A caller that stopped waiting dropped its receiver; the
                // decode checks this between tokens and stops early.
                let abandoned = || reply.is_closed();
                let result = state.chat(&mut ctx, &request, deltas.as_ref(), &abandoned);
                let _ = reply.send(result);
            }
        }
    }

    log::info!("llama worker shutting down, releasing model");
}

/// A prompt split into the half worth pinning and the half that must be
/// evaluated per photo. `prefix` is `None` when the chat template does not
/// produce a clean split, in which case `tail` is the entire prompt.
struct SplitRender {
    prefix: Option<String>,
    tail: String,
}

struct WorkerState<'a> {
    model: &'a LlamaModel,
    mtmd: Option<&'a MtmdContext>,
    prompt_format: PromptFormat,
    tok_env: toktrie::TokEnv,
    prefix: Option<PinnedPrefix>,
    /// What the last conversation left in sequence 0: its prompt and the
    /// answer's tokens. `None` when sequence 0 holds anything else.
    conversation: Option<Vec<Held>>,
    n_parallel: u32,
    /// The per-photo window, i.e. what every budget check has to measure
    /// against. Never `ctx.n_ctx()`, which is the whole cache.
    n_ctx_seq: i32,
    /// The Max Tokens value the clamp was last reported for. A run clamps
    /// every photo the same way, and one warning says it; a line per photo
    /// would bury the rest of the log.
    clamp_reported: Option<u32>,
}

impl WorkerState<'_> {
    /// Apply the chat template, optionally with a leading system turn.
    fn apply_template(
        &self,
        template: &LlamaChatTemplate,
        system: Option<&str>,
        user: &str,
        add_ass: bool,
    ) -> Result<String, LlamaError> {
        let mut messages = Vec::new();
        if let Some(system) = system {
            messages.push(
                LlamaChatMessage::new("system".to_string(), system.to_string())
                    .map_err(|e| LlamaError::Prompt(e.to_string()))?,
            );
        }
        messages.push(
            LlamaChatMessage::new("user".to_string(), user.to_string())
                .map_err(|e| LlamaError::Prompt(e.to_string()))?,
        );
        self.model
            .apply_chat_template(template, &messages, add_ass)
            .map_err(|e| LlamaError::Prompt(e.to_string()))
    }

    fn render(&self, system: &str, user: &str, add_ass: bool) -> Result<String, LlamaError> {
        match &self.prompt_format {
            PromptFormat::Gemma4 => {
                let mut turns = Vec::with_capacity(2);
                if !system.is_empty() {
                    turns.push(Turn {
                        role: "system",
                        text: system,
                    });
                }
                turns.push(Turn {
                    role: "user",
                    text: user,
                });
                Ok(render_gemma4(&turns, add_ass))
            }
            PromptFormat::Builtin(template) => {
                let system = (!system.is_empty()).then_some(system);
                self.apply_template(template, system, user, add_ass)
            }
            PromptFormat::Plain => Ok(if system.is_empty() {
                user.to_string()
            } else {
                format!("{system}\n\n{user}")
            }),
        }
    }

    /// Render the complete prompt once, then cut it immediately after the
    /// run-constant text.
    ///
    /// Rendering the stable half as a *separate* prompt does not work: a chat
    /// template closes the user turn at the end of the message, so the closing
    /// tag lands in the middle of what should be the shared prefix and the two
    /// renders diverge. Locating the stable text inside the full render instead
    /// yields a genuine prefix — template header, system turn, opening user tag
    /// and the stable text — without assuming anything about the template's
    /// syntax. If the text cannot be located (a template that escapes or
    /// rewrites content), pinning is skipped rather than risking a bad split.
    ///
    /// Note that prefix and tail are tokenized separately, so the token
    /// sequence can differ by one token at the seam versus a single-pass
    /// tokenization. That is inherent to prefix caching and harmless here: the
    /// split point is identical on every photo, so the model always sees the
    /// same tokenization for the same prompt shape.
    fn split_render(&self, request: &GenerationRequest) -> Result<SplitRender, LlamaError> {
        // A newline right after the stable text keeps the cut on a boundary the
        // tokenizer already treats as a break.
        let mut user = request.stable_prompt.clone();
        if !user.is_empty() {
            user.push('\n');
        }
        if !request.per_photo_prompt.is_empty() {
            user.push('\n');
            user.push_str(&request.per_photo_prompt);
        }
        // The media marker is where mtmd splices in the image tokens. It goes
        // last so every text token stays ahead of the image and the prefix
        // remains a contiguous run.
        if request.image.is_some() {
            user.push('\n');
            user.push_str(mtmd_default_marker());
        }

        let full = self.render(&request.system_prompt, &user, true)?;

        if !request.stable_prompt.is_empty() {
            if let Some(start) = full.find(&request.stable_prompt) {
                // Include the trailing newline we added, so the tail always
                // begins at the same kind of boundary. A template that trims
                // the message has dropped it when nothing follows; cutting
                // there anyway would tear its next tag apart.
                let cut = start + request.stable_prompt.len() + 1;
                if full.as_bytes().get(cut - 1) == Some(&b'\n') {
                    return Ok(SplitRender {
                        prefix: Some(full[..cut].to_string()),
                        tail: full[cut..].to_string(),
                    });
                }
            }
            log::debug!(
                "llama prefix cache disabled: the stable prompt is not present verbatim in the \
                 rendered chat template"
            );
        }
        Ok(SplitRender {
            prefix: None,
            tail: full,
        })
    }

    /// Ensure sequence 0 holds the KV for `prefix_text`, re-evaluating only if
    /// the text changed. Returns the prefix length in tokens and whether the
    /// existing cache was reused.
    fn ensure_prefix(
        &mut self,
        ctx: &mut LlamaContext,
        prefix_text: &str,
    ) -> Result<(i32, bool), LlamaError> {
        let mut hasher = DefaultHasher::new();
        prefix_text.hash(&mut hasher);
        let hash = hasher.finish();

        if let Some(pinned) = &self.prefix {
            if pinned.hash == hash {
                // Logged because this is the whole point of the crate, and a
                // silent hit is indistinguishable from no prefix caching at
                // all when reading a debug log.
                log::debug!("llama prefix cache hit: reusing {} tokens", pinned.len);
                return Ok((pinned.len, true));
            }
        }

        // A changed prefix invalidates every sequence, since the per-photo ones
        // are copies of it.
        self.prefix = None;
        ctx.clear_kv_cache();

        let tokens = self
            .model
            .str_to_token(prefix_text, AddBos::Always)
            .map_err(|e| LlamaError::Prompt(format!("tokenizing the prompt failed: {e}")))?;
        let len = i32::try_from(tokens.len())
            .map_err(|_| LlamaError::Prompt("the prompt is implausibly long".to_string()))?;

        let n_ctx_seq = self.n_ctx_seq;
        if len >= n_ctx_seq {
            return Err(LlamaError::ContextOverflow(format!(
                "the fixed part of the prompt is {len} tokens but each photo only gets \
                 {n_ctx_seq} of the context window. Shrink the keyword taxonomy or catalog \
                 vocabulary, lower Photos in parallel, or raise the context size in the plugin \
                 settings."
            )));
        }

        // A catalog vocabulary of a few hundred keywords can outgrow `n_batch`.
        eval_tokens(ctx, &tokens, PREFIX_SEQ, 0)?;

        self.prefix = Some(PinnedPrefix { hash, len });
        log::debug!("llama prefix cache miss: evaluated {len} tokens");
        Ok((len, false))
    }

    fn generate_batch(
        &mut self,
        ctx: &mut LlamaContext,
        requests: &[GenerationRequest],
    ) -> Vec<Result<GenerationOutput, LlamaError>> {
        let mut results = Vec::with_capacity(requests.len());
        for chunk in requests.chunks(self.n_parallel as usize) {
            results.append(&mut self.generate_chunk(ctx, chunk));
        }
        results
    }

    fn generate_chunk(
        &mut self,
        ctx: &mut LlamaContext,
        requests: &[GenerationRequest],
    ) -> Vec<Result<GenerationOutput, LlamaError>> {
        let mut results: Vec<Result<GenerationOutput, LlamaError>> = Vec::new();
        let mut slots: Vec<Slot> = Vec::new();
        let mut prefix_reused = false;

        // Stage timing, batch-level because that is the unit that is real
        // here: every live sequence decodes together, one token per sequence
        // per step, so per-photo decode time does not exist to be measured.
        // `prefill` covers vision-encode, prompt evaluation, the grammar
        // setup in `build_sampler` and the first sampled token — everything
        // before the decode loop. Splitting the grammar out separately is
        // worth it on the MLX backend, where the constraint compile runs into
        // hundreds of milliseconds; llguidance builds its parser here and has
        // not shown up as a cost worth its own timer.
        let t_prefill = std::time::Instant::now();

        // Pin the chunk's shared prefix and hand it to every sequence *before*
        // any photo appends a tail: sequence 0 both holds the prefix and serves
        // the first photo, and the copy is only valid while sequence 0 holds
        // nothing else.
        let (chunk_prefix, mut seeding) =
            match self.prepare_chunk(ctx, requests, &mut prefix_reused) {
                Ok(prepared) => prepared,
                // The shared prefix is shared: if it cannot be evaluated, no photo
                // in this chunk can run, and each one has to say so.
                Err(e) => return requests.iter().map(|_| Err(clone_err(&e))).collect(),
            };

        for (idx, request) in requests.iter().enumerate() {
            let seq_id = i32::try_from(idx).unwrap_or(i32::MAX);
            let prefilled = match seeding[idx].take() {
                Some(e) => Err(e),
                None => self.prefill_one(ctx, request, idx, seq_id, chunk_prefix.as_ref()),
            };
            match prefilled {
                Ok(slot) => {
                    results.push(Ok(GenerationOutput::default()));
                    slots.push(slot);
                }
                Err(e) => {
                    // Drop anything this sequence wrote, so one bad photo
                    // cannot corrupt the cache for the rest of the batch.
                    // Sequence 0 keeps the pinned prefix; everything past it
                    // goes.
                    let keep = if seq_id == PREFIX_SEQ {
                        self.prefix.as_ref().map_or(0, |p| p.len)
                    } else {
                        0
                    };
                    self.release_tail(ctx, seq_id, keep);
                    results.push(Err(e));
                }
            }
        }

        let prefill_ms = t_prefill.elapsed().as_secs_f64() * 1000.0;
        let photos = slots.len();

        let t_decode = std::time::Instant::now();
        if !slots.is_empty() {
            if let Err(e) = self.decode(ctx, &mut slots) {
                for slot in &slots {
                    results[slot.idx] = Err(clone_err(&e));
                }
            }
        }
        let decode_ms = t_decode.elapsed().as_secs_f64() * 1000.0;

        let mut total_prompt: u32 = 0;
        let mut total_completion: u32 = 0;
        for slot in slots {
            // Release only this photo's tail; sequence 0 keeps the prefix. The
            // length is the slot's own: a photo that fell back to evaluating its
            // whole prompt holds no prefix, and keeping bytes of its prompt
            // would leave the next batch reading them as one.
            self.release_tail(ctx, slot.seq_id, slot.prefix_len);
            if results[slot.idx].is_ok() {
                total_prompt = total_prompt.saturating_add(slot.prompt_tokens);
                total_completion = total_completion.saturating_add(slot.completion_tokens);
                results[slot.idx] = Ok(GenerationOutput {
                    text: slot.text,
                    prompt_tokens: slot.prompt_tokens,
                    completion_tokens: slot.completion_tokens,
                    prefix_reused,
                    finish: slot.finish,
                });
            }
        }

        if photos > 0 {
            // Tokens per second is over the batch: with `n_parallel > 1` the
            // weights are read once per step for every sequence at once, so
            // the rate rises with batch width while per-photo latency does
            // not. That is the whole point of batching, and reading the rate
            // as a per-photo figure would misread it.
            let rate = if decode_ms > 0.0 {
                f64::from(total_completion) / (decode_ms / 1000.0)
            } else {
                0.0
            };
            log::debug!(
                "stages: photos={photos} prefill={prefill_ms:.1}ms decode={decode_ms:.1}ms | \
                 tokens: prompt={total_prompt} out={total_completion} | \
                 decode {rate:.1} tok/s (batch) | prefix_reused={prefix_reused}"
            );
        }
        results
    }

    /// Drops everything a sequence holds past `keep`.
    ///
    /// Some models (recurrent ones, sliding-window attention) cannot give up
    /// part of a sequence and say so. What is left then is not the prefix any
    /// more, so the whole sequence goes, and with sequence 0 the record of the
    /// prefix: the next photo evaluates it again instead of continuing from
    /// the last photo's text.
    fn release_tail(&mut self, ctx: &mut LlamaContext, seq_id: i32, keep: i32) {
        if ctx
            .kv_cache_seq_rm(seq_id, Some(keep.cast_unsigned()), None)
            .is_ok()
        {
            return;
        }
        log::debug!("llama: sequence {seq_id} cannot be shortened to {keep} tokens; clearing it");
        let _ = ctx.kv_cache_seq_rm(seq_id, None, None);
        if seq_id == PREFIX_SEQ {
            self.prefix = None;
        }
    }

    /// Evaluate the chunk's shared prefix into sequence 0 and copy it into the
    /// chunk's other sequences.
    ///
    /// This runs before any photo appends its tail, which is what makes the copy
    /// legal (llama.cpp asserts `seq_cp() is only supported for full KV buffers`)
    /// and what makes sharing sequence 0 with the first photo safe.
    ///
    /// Returns the pinned prefix, if the chunk has one, and per request the
    /// error that stopped its sequence from being seeded.
    fn prepare_chunk(
        &mut self,
        ctx: &mut LlamaContext,
        requests: &[GenerationRequest],
        prefix_reused: &mut bool,
    ) -> Result<(Option<ChunkPrefix>, Vec<Option<LlamaError>>), LlamaError> {
        let mut seeding: Vec<Option<LlamaError>> = requests.iter().map(|_| None).collect();

        // A render failure is reported per photo by `prefill_one`, on the photo
        // it belongs to; here it only means there is nothing to pin.
        let prefix_text = requests
            .first()
            .and_then(|first| self.split_render(first).ok())
            .and_then(|split| split.prefix);
        let Some(prefix_text) = prefix_text else {
            // Every photo will evaluate its whole prompt, starting by clearing
            // its sequence — including sequence 0, so nothing may stay pinned.
            self.prefix = None;
            return Ok((None, seeding));
        };

        let (len, reused) = self.ensure_prefix(ctx, &prefix_text)?;
        *prefix_reused = reused;

        for (idx, seeded) in seeding.iter_mut().enumerate().skip(1) {
            let seq_id = i32::try_from(idx).unwrap_or(i32::MAX);
            if let Err(e) = ctx.kv_cache_seq_cp(PREFIX_SEQ, seq_id, None, None) {
                *seeded = Some(LlamaError::Inference(format!(
                    "seeding sequence {seq_id} failed: {e}"
                )));
            }
        }

        Ok((
            Some(ChunkPrefix {
                text: prefix_text,
                len,
            }),
            seeding,
        ))
    }

    /// Hand a sequence to a photo that evaluates its whole prompt. Sequence 0
    /// doubles as the prefix's home, so emptying it un-pins the prefix too.
    fn clear_seq(&mut self, ctx: &mut LlamaContext, seq_id: i32) -> Result<(), LlamaError> {
        if seq_id == PREFIX_SEQ {
            self.prefix = None;
        }
        ctx.kv_cache_seq_rm(seq_id, None, None).map_err(|e| {
            LlamaError::Inference(format!("clearing sequence {seq_id} failed: {e}"))
        })?;
        Ok(())
    }

    /// [`fit_output_budget`] against this engine's per-photo window, saying
    /// so when Max Tokens had to give way.
    fn output_budget(&mut self, prompt: PromptSize, max_tokens: u32) -> Result<u32, LlamaError> {
        let budget = fit_output_budget(prompt, max_tokens, self.n_ctx_seq)?;
        if budget < max_tokens {
            let message = format!(
                "Max Tokens {max_tokens} does not fit beside a {}-token photo prompt in the {} \
                 tokens each photo gets of the context window; answering in at most {budget} \
                 tokens instead. A complete answer needs a few hundred, so this costs nothing \
                 unless the model rambles. Raise Context size for more room.",
                prompt.total(),
                self.n_ctx_seq
            );
            if self.clamp_reported == Some(max_tokens) {
                log::debug!("{message}");
            } else {
                self.clamp_reported = Some(max_tokens);
                log::warn!("{message} (Logged once per run.)");
            }
        }
        Ok(budget)
    }

    fn prefill_one(
        &mut self,
        ctx: &mut LlamaContext,
        request: &GenerationRequest,
        idx: usize,
        seq_id: i32,
        chunk_prefix: Option<&ChunkPrefix>,
    ) -> Result<Slot, LlamaError> {
        if request.image.is_some() && self.mtmd.is_none() {
            return Err(LlamaError::Prompt(
                "this model has no multimodal projector loaded, so it cannot analyse images"
                    .to_string(),
            ));
        }

        let split = self.split_render(request)?;
        // `prepare_chunk` already evaluated the chunk's prefix and seeded this
        // sequence with it. Re-pinning here would clear the cache out from under
        // the photos already prefilled in this chunk.
        let shared = match (&split.prefix, chunk_prefix) {
            (Some(text), Some(chunk)) => text == &chunk.text,
            _ => false,
        };
        let (prefix_len, tail, add_special) = if shared {
            // The prefix carries BOS and the template's opening tags; re-adding
            // specials for the tail would corrupt both.
            (chunk_prefix.map_or(0, |c| c.len), split.tail, false)
        } else {
            // Either the template gave no clean split, or this photo's stable
            // half differs from the one the chunk pinned. Evaluate the whole
            // prompt into this sequence instead — correct, just not cached.
            self.clear_seq(ctx, seq_id)?;
            let whole = match split.prefix {
                Some(prefix) => prefix + &split.tail,
                None => split.tail,
            };
            (0, whole, true)
        };

        let n_batch = i32::try_from(ctx.n_batch()).unwrap_or(512);
        let mut sampler = self.build_sampler(request.schema.as_ref(), request.temperature)?;

        let (n_past, tail_tokens, budget) = match self.mtmd {
            Some(mtmd) => {
                let bitmap = match &request.image {
                    Some(image) => Some(
                        MtmdBitmap::from_image_data(image.width, image.height, &image.data)
                            .map_err(|e| LlamaError::Image(e.to_string()))?,
                    ),
                    None => None,
                };
                let bitmaps: Vec<&MtmdBitmap> = bitmap.iter().collect();
                let chunks = mtmd
                    .tokenize(
                        MtmdInputText {
                            text: tail,
                            add_special,
                            parse_special: true,
                        },
                        &bitmaps,
                    )
                    .map_err(|e| {
                        LlamaError::Prompt(format!("preparing the photo prompt failed: {e}"))
                    })?;
                let tail_tokens = i32::try_from(chunks.total_tokens()).unwrap_or(i32::MAX);
                let image = image_tokens(&chunks);
                let size = PromptSize {
                    fixed: prefix_len,
                    text: prefix_len + tail_tokens - image,
                    image,
                };
                let budget = self.output_budget(size, request.max_tokens)?;
                let n_past = chunks
                    .eval_chunks(mtmd, ctx, prefix_len, seq_id, n_batch, true)
                    .map_err(|e| {
                        LlamaError::Inference(format!("evaluating the photo prompt failed: {e}"))
                    })?;
                (n_past, tail_tokens, budget)
            }
            None => {
                let bos = if add_special {
                    AddBos::Always
                } else {
                    AddBos::Never
                };
                let tokens = self.model.str_to_token(&tail, bos).map_err(|e| {
                    LlamaError::Prompt(format!("tokenizing the prompt failed: {e}"))
                })?;
                let tail_tokens = i32::try_from(tokens.len()).unwrap_or(i32::MAX);
                let size = PromptSize {
                    fixed: prefix_len,
                    text: prefix_len + tail_tokens,
                    image: 0,
                };
                let budget = self.output_budget(size, request.max_tokens)?;

                eval_tokens(ctx, &tokens, seq_id, prefix_len)?;
                (prefix_len + tail_tokens, tail_tokens, budget)
            }
        };

        // Sample this sequence's first token *now*, while its own decode still
        // owns the logits buffer. Deferring it would lose them to the next
        // sequence's prefill.
        //
        // The index is a *batch* index, not a logits-row index: the prefill
        // requested logits only for its final token, so anything but -1 ("the
        // last output") aborts inside llama.cpp.
        // NB: `sample()` already accepts the token into the sampler chain.
        // Calling `accept()` again double-feeds the grammar matcher, which
        // corrupts its state; `llg_apply` then fails to compute a mask and
        // silently stops constraining, so the model quietly ignores the schema.
        let first = sampler.sample(ctx, -1);

        let mut slot = Slot {
            idx,
            seq_id,
            prefix_len,
            n_past,
            prompt_tokens: (prefix_len + tail_tokens).cast_unsigned(),
            completion_tokens: 0,
            text: String::new(),
            bytes: Vec::new(),
            sampler,
            budget,
            next_input: None,
            logit_idx: -1,
            done: false,
            finish: FinishReason::Stop,
            guard: RepetitionGuard::default(),
        };
        if self.model.is_eog_token(first) {
            slot.done = true;
        } else {
            // A single token cannot be a loop yet.
            let _ = slot.push_token(self.model, first);
            slot.next_input = Some(first);
        }
        Ok(slot)
    }

    /// Render a conversation through the chat template, with the media
    /// marker after the text of every turn that carries a photo. mtmd hands
    /// the bitmaps out in marker order, which is turn order.
    fn render_chat(&self, messages: &[ChatMessage]) -> Result<String, LlamaError> {
        let marker = mtmd_default_marker();
        let content = |message: &ChatMessage| {
            // A marker that arrived inside the text (a caption, a tool
            // result) would claim a photo nobody sent.
            let mut text = message.text.replace(marker, "");
            for _ in &message.images {
                text.push('\n');
                text.push_str(marker);
            }
            text
        };
        let template = match &self.prompt_format {
            PromptFormat::Gemma4 => {
                let texts: Vec<String> = messages.iter().map(content).collect();
                let turns: Vec<Turn<'_>> = messages
                    .iter()
                    .zip(&texts)
                    .map(|(m, text)| Turn { role: m.role, text })
                    .collect();
                return Ok(render_gemma4(&turns, true));
            }
            PromptFormat::Builtin(template) => template,
            PromptFormat::Plain => {
                let mut prompt = messages
                    .iter()
                    .map(|m| format!("{}: {}", m.role, content(m)))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                prompt.push_str("\n\nassistant:");
                return Ok(prompt);
            }
        };
        let turns = messages
            .iter()
            .map(|m| {
                LlamaChatMessage::new(m.role.to_string(), content(m))
                    .map_err(|e| LlamaError::Prompt(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.model
            .apply_chat_template(template, &turns, true)
            .map_err(|e| LlamaError::Prompt(e.to_string()))
    }

    /// Answer a conversation in sequence 0, sending text to `deltas` as it
    /// is decoded.
    ///
    /// Sequence 0 keeps what the turn evaluated, and the next turn evaluates
    /// only what follows the part it shares with it ([`shared_prefix`]): the
    /// tool list and the history up to the last turn are most of every
    /// prompt. Anything else in the cache — the pinned indexing prefix and its
    /// copies — is cleared first; the next indexing batch pins its prefix
    /// again.
    fn chat(
        &mut self,
        ctx: &mut LlamaContext,
        request: &ChatRequest,
        deltas: Option<&UnboundedSender<String>>,
        abandoned: &dyn Fn() -> bool,
    ) -> Result<GenerationOutput, LlamaError> {
        let held = self.conversation.take();
        // On failure what the cache holds is not known, so `conversation`
        // stays `None` and the next turn starts from scratch.
        let (output, items) = self.chat_turn(ctx, request, held, deltas, abandoned)?;
        self.conversation = Some(items);
        Ok(output)
    }

    fn chat_turn(
        &mut self,
        ctx: &mut LlamaContext,
        request: &ChatRequest,
        held: Option<Vec<Held>>,
        deltas: Option<&UnboundedSender<String>>,
        abandoned: &dyn Fn() -> bool,
    ) -> Result<(GenerationOutput, Vec<Held>), LlamaError> {
        let images: Vec<&crate::RgbImage> =
            request.messages.iter().flat_map(|m| &m.images).collect();
        if !images.is_empty() && self.mtmd.is_none() {
            return Err(LlamaError::Prompt(
                "this model has no multimodal projector loaded, so it cannot look at photos"
                    .to_string(),
            ));
        }

        let prompt = self.render_chat(&request.messages)?;
        let n_ctx_seq = self.n_ctx_seq;
        let (mut items, chunks) = match self.mtmd {
            Some(mtmd) => {
                let bitmaps = images
                    .iter()
                    .map(|image| bitmap_with_id(image))
                    .collect::<Result<Vec<_>, _>>()?;
                let bitmaps: Vec<&MtmdBitmap> = bitmaps.iter().collect();
                let chunks = mtmd
                    .tokenize(
                        MtmdInputText {
                            text: prompt,
                            add_special: true,
                            parse_special: true,
                        },
                        &bitmaps,
                    )
                    .map_err(|e| {
                        LlamaError::Prompt(format!("preparing the conversation failed: {e}"))
                    })?;
                (held_items(&chunks), Some(chunks))
            }
            None => {
                let tokens = self
                    .model
                    .str_to_token(&prompt, AddBos::Always)
                    .map_err(|e| {
                        LlamaError::Prompt(format!("tokenizing the conversation failed: {e}"))
                    })?;
                (tokens.into_iter().map(Held::Token).collect(), None)
            }
        };
        let prompt_tokens = match &chunks {
            Some(chunks) => i32::try_from(chunks.total_tokens()).unwrap_or(i32::MAX),
            None => i32::try_from(items.len()).unwrap_or(i32::MAX),
        };
        check_chat_budget(prompt_tokens, request.max_tokens, n_ctx_seq)?;

        let continued = self.continue_conversation(ctx, held.as_deref(), &items)?;
        let reused = continued.is_some();
        let mut n_past = match continued {
            Some(n_past) => n_past,
            None => {
                self.prefix = None;
                ctx.clear_kv_cache();
                match (self.mtmd, &chunks) {
                    (Some(mtmd), Some(chunks)) => {
                        let n_batch = i32::try_from(ctx.n_batch()).unwrap_or(512);
                        chunks
                            .eval_chunks(mtmd, ctx, 0, PREFIX_SEQ, n_batch, true)
                            .map_err(|e| {
                                LlamaError::Inference(format!(
                                    "evaluating the conversation failed: {e}"
                                ))
                            })?
                    }
                    _ => {
                        let tokens: Vec<LlamaToken> = items.iter().filter_map(token_of).collect();
                        eval_tokens(ctx, &tokens, PREFIX_SEQ, 0)?;
                        prompt_tokens
                    }
                }
            }
        };

        // `sample()` accepts the token into the chain itself — see the note
        // in `prefill_one` on why accepting again breaks the grammar.
        let mut sampler = self.build_sampler(request.schema.as_ref(), request.temperature)?;
        let mut token = sampler.sample(ctx, -1);
        let budget = request.max_tokens.max(1);
        let mut bytes = Vec::new();
        let mut stream = Utf8Stream::default();
        let mut completion_tokens = 0u32;
        let mut finish = FinishReason::Stop;
        let mut batch = LlamaBatch::new(1, 1);
        while !self.model.is_eog_token(token) {
            // A piece that will not render costs its text, not the answer —
            // the same as `Slot::push_token`.
            let piece = token_bytes(self.model, token).unwrap_or_default();
            bytes.extend_from_slice(&piece);
            completion_tokens += 1;
            if let (Some(deltas), Some(text)) = (deltas, stream.push(&piece)) {
                let _ = deltas.send(text);
            }
            if completion_tokens >= budget {
                finish = FinishReason::Length;
                break;
            }
            if n_past >= n_ctx_seq {
                finish = FinishReason::ContextFull;
                break;
            }
            if abandoned() {
                break;
            }
            batch.clear();
            batch
                .add(token, n_past, &[PREFIX_SEQ], true)
                .map_err(|e| LlamaError::Inference(format!("building the batch failed: {e}")))?;
            ctx.decode(&mut batch)
                .map_err(|e| LlamaError::Inference(format!("decode failed: {e}")))?;
            // The answer stays in the cache too: the next turn's prompt
            // repeats it, and when it repeats it token for token, it is shared.
            items.push(Held::Token(token));
            n_past += 1;
            token = sampler.sample(ctx, -1);
        }
        if let (Some(deltas), Some(rest)) = (deltas, stream.finish()) {
            let _ = deltas.send(rest);
        }

        let output = GenerationOutput {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            prompt_tokens: prompt_tokens.cast_unsigned(),
            completion_tokens,
            prefix_reused: reused,
            finish,
        };
        Ok((output, items))
    }

    /// Keep what sequence 0 shares with the next prompt and evaluate the
    /// rest. Returns the new `n_past`, or `None` when the turn has to start
    /// from scratch: nothing is shared, a new image follows the shared part
    /// (the bindings evaluate image chunks only as a whole prompt), or the
    /// cache would not give up the end of the sequence.
    fn continue_conversation(
        &self,
        ctx: &mut LlamaContext,
        held: Option<&[Held]>,
        next: &[Held],
    ) -> Result<Option<i32>, LlamaError> {
        let Some(held) = held else {
            return Ok(None);
        };
        let (shared, keep) = shared_prefix(held, next);
        let rest: Option<Vec<LlamaToken>> = next[shared..].iter().map(token_of).collect();
        let Some(rest) = rest.filter(|_| shared > 0) else {
            return Ok(None);
        };
        let keep_u32 = u32::try_from(keep).unwrap_or(0);
        if ctx
            .kv_cache_seq_rm(PREFIX_SEQ, Some(keep_u32), None)
            .is_err()
        {
            return Ok(None);
        }
        // Sliding-window layers may have let go of early positions; then what
        // is left is not the shared part any more.
        if ctx.kv_cache_seq_pos_min(PREFIX_SEQ) > 0
            || ctx.kv_cache_seq_pos_max(PREFIX_SEQ) != keep - 1
        {
            return Ok(None);
        }
        eval_tokens(ctx, &rest, PREFIX_SEQ, keep)?;
        log::debug!(
            "llama chat: reused {keep} positions of the conversation, evaluated {}",
            rest.len()
        );
        Ok(Some(keep + i32::try_from(rest.len()).unwrap_or(i32::MAX)))
    }

    fn build_sampler(
        &self,
        schema: Option<&serde_json::Value>,
        temperature: f32,
    ) -> Result<LlamaSampler, LlamaError> {
        let mut stages = Vec::new();
        if let Some(schema) = schema {
            let parser = json_parser(&self.tok_env, schema)?;
            stages.push(LlamaSampler::from(llguidance::Matcher::new(Ok(parser))));
        }
        // DRY penalises a token for extending a sequence that already occurred
        // earlier in the answer, more steeply the longer the repeat. It works
        // against the loops of issue #490 without touching what a normal
        // answer looks like: the breakers reset it at every quote, colon and
        // newline, so the JSON's own structure and a keyword that recurs in
        // another group are never penalised, and nothing shorter than
        // `allowed_length` + 1 tokens counts as a repeat. Applied after the
        // grammar, it only ever reorders tokens the grammar allows; a token
        // the grammar forces is still the one chosen. Values are the ones its
        // author recommends.
        stages.push(LlamaSampler::dry(
            self.model,
            DRY_MULTIPLIER,
            DRY_BASE,
            DRY_ALLOWED_LENGTH,
            DRY_PENALTY_LAST_N,
            ["\n", ":", "\"", "*"],
        ));
        if temperature <= 0.0 {
            stages.push(LlamaSampler::greedy());
        } else {
            stages.push(LlamaSampler::temp(temperature));
            stages.push(LlamaSampler::dist(0));
        }
        Ok(LlamaSampler::chain_simple(stages))
    }

    /// Decode every live sequence together, one token per sequence per step.
    /// This is where batching pays off: the weights are read once per step
    /// regardless of how many photos are in flight.
    fn decode(&self, ctx: &mut LlamaContext, slots: &mut [Slot]) -> Result<(), LlamaError> {
        let n_ctx_seq = self.n_ctx_seq;
        let capacity = slots.len().max(1);
        let mut batch = LlamaBatch::new(capacity, i32::try_from(capacity).unwrap_or(1) + 1);

        loop {
            batch.clear();
            let mut any = false;
            for slot in slots.iter_mut() {
                slot.logit_idx = -1;
                if slot.done {
                    continue;
                }
                if slot.completion_tokens >= slot.budget {
                    slot.done = true;
                    slot.finish = FinishReason::Length;
                    continue;
                }
                if slot.n_past >= n_ctx_seq {
                    slot.done = true;
                    slot.finish = FinishReason::ContextFull;
                    continue;
                }
                let Some(token) = slot.next_input else {
                    slot.done = true;
                    continue;
                };
                slot.logit_idx = batch.n_tokens();
                batch
                    .add(token, slot.n_past, &[slot.seq_id], true)
                    .map_err(|e| {
                        LlamaError::Inference(format!("building the batch failed: {e}"))
                    })?;
                any = true;
            }
            if !any {
                break;
            }

            ctx.decode(&mut batch)
                .map_err(|e| LlamaError::Inference(format!("decode failed: {e}")))?;

            for slot in slots.iter_mut() {
                if slot.done || slot.logit_idx < 0 {
                    continue;
                }
                slot.n_past += 1;
                // `sample()` accepts internally — see the note in `prefill_one`.
                let token = slot.sampler.sample(ctx, slot.logit_idx);
                if self.model.is_eog_token(token) {
                    slot.done = true;
                    slot.next_input = None;
                    continue;
                }
                if let Some(period) = slot.push_token(self.model, token) {
                    // Every further token would repeat the loop until the
                    // budget ran out; see `crate::repetition`.
                    log::info!(
                        "llama: stopped an answer after {} tokens because it keeps repeating a \
                         {period}-token sequence",
                        slot.completion_tokens
                    );
                    slot.done = true;
                    slot.finish = FinishReason::Repetition;
                    slot.next_input = None;
                    continue;
                }
                slot.next_input = Some(token);
            }
        }

        for slot in slots.iter_mut() {
            slot.finish();
        }
        Ok(())
    }
}

struct Slot {
    idx: usize,
    seq_id: i32,
    /// How much of this sequence is shared prefix and must survive cleanup.
    prefix_len: i32,
    n_past: i32,
    prompt_tokens: u32,
    completion_tokens: u32,
    text: String,
    /// Raw piece bytes. A single UTF-8 character can straddle two tokens, so
    /// the bytes are accumulated and decoded once at the end rather than
    /// per token.
    bytes: Vec<u8>,
    sampler: LlamaSampler,
    budget: u32,
    next_input: Option<LlamaToken>,
    logit_idx: i32,
    done: bool,
    /// Why the answer ended; meaningful once `done`.
    finish: FinishReason,
    guard: RepetitionGuard,
}

impl Slot {
    /// Append a token to the answer. Returns the length of the repeated unit
    /// once the answer has started looping.
    fn push_token(&mut self, model: &LlamaModel, token: LlamaToken) -> Option<usize> {
        if let Ok(piece) = token_bytes(model, token) {
            self.bytes.extend_from_slice(&piece);
        }
        self.completion_tokens += 1;
        self.guard.push(token.0)
    }

    fn finish(&mut self) {
        self.text = String::from_utf8_lossy(&self.bytes).into_owned();
    }
}

fn token_bytes(model: &LlamaModel, token: LlamaToken) -> Result<Vec<u8>, LlamaError> {
    use llama_cpp_2::TokenToStringError;
    match model.token_to_piece_bytes(token, 32, false, None) {
        Ok(bytes) => Ok(bytes),
        // llama.cpp reports the required size as a negative number.
        Err(TokenToStringError::InsufficientBufferSpace(needed)) => model
            .token_to_piece_bytes(token, usize::try_from(-needed).unwrap_or(256), false, None)
            .map_err(|e| LlamaError::Inference(e.to_string())),
        Err(e) => Err(LlamaError::Inference(e.to_string())),
    }
}

/// The bitmap mtmd tokenizes, named by a hash of its pixels so its chunk can
/// be recognised in the next turn's prompt ([`Held::Image`]).
fn bitmap_with_id(image: &crate::RgbImage) -> Result<MtmdBitmap, LlamaError> {
    let bitmap = MtmdBitmap::from_image_data(image.width, image.height, &image.data)
        .map_err(|e| LlamaError::Image(e.to_string()))?;
    let mut hasher = DefaultHasher::new();
    (image.width, image.height, &image.data).hash(&mut hasher);
    bitmap
        .set_id(&format!("{:016x}", hasher.finish()))
        .map_err(|e| LlamaError::Image(e.to_string()))?;
    Ok(bitmap)
}

/// A tokenized prompt as [`Held`] items. An image chunk without an id is
/// never shared: it gets one no other image has.
fn held_items(chunks: &MtmdInputChunks) -> Vec<Held> {
    let mut items = Vec::new();
    for index in 0..chunks.len() {
        let Some(chunk) = chunks.get(index) else {
            continue;
        };
        match chunk.chunk_type() {
            MtmdInputChunkType::Text => {
                items.extend(
                    chunk
                        .text_tokens()
                        .unwrap_or_default()
                        .iter()
                        .map(|t| Held::Token(*t)),
                );
            }
            _ => items.push(Held::Image {
                id: chunk
                    .id()
                    .unwrap_or_else(|| format!("unnamed-{index}-{}", items.len())),
                positions: chunk.n_positions(),
            }),
        }
    }
    items
}

fn token_of(item: &Held) -> Option<LlamaToken> {
    match item {
        Held::Token(token) => Some(*token),
        Held::Image { .. } => None,
    }
}

/// Evaluate `tokens` into `seq_id`, the first at position `start`.
///
/// Fed in slices of `n_batch`, since a larger batch is rejected outright.
/// Only the very last token requests logits, which is all a following
/// `sample(ctx, -1)` reads.
fn eval_tokens(
    ctx: &mut LlamaContext,
    tokens: &[LlamaToken],
    seq_id: i32,
    start: i32,
) -> Result<(), LlamaError> {
    let n_batch = usize::try_from(ctx.n_batch()).unwrap_or(512).max(1);
    let first = usize::try_from(start).unwrap_or(0);
    let mut start = 0usize;
    for slice in tokens.chunks(n_batch) {
        let mut batch = LlamaBatch::new(slice.len(), 1);
        for (offset, token) in slice.iter().enumerate() {
            let index = start + offset;
            let pos = i32::try_from(first + index).unwrap_or(i32::MAX);
            batch
                .add(*token, pos, &[seq_id], index + 1 == tokens.len())
                .map_err(|e| {
                    LlamaError::Inference(format!("building the prompt batch failed: {e}"))
                })?;
        }
        ctx.decode(&mut batch)
            .map_err(|e| LlamaError::Inference(format!("evaluating the prompt failed: {e}")))?;
        start += slice.len();
    }
    Ok(())
}

/// Turns token bytes into text without splitting a character. A UTF-8
/// character can straddle two tokens, so an incomplete tail waits for the
/// next token.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    /// The text the bytes so far complete, if any. Invalid bytes become
    /// U+FFFD, exactly as `String::from_utf8_lossy` renders the final text.
    fn push(&mut self, bytes: &[u8]) -> Option<String> {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    out.push_str(text);
                    self.pending.clear();
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    out.push_str(std::str::from_utf8(&self.pending[..valid]).unwrap_or_default());
                    match e.error_len() {
                        None => {
                            self.pending.drain(..valid);
                            break;
                        }
                        Some(len) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            self.pending.drain(..valid + len);
                        }
                    }
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Whatever was still waiting for the rest of a character.
    fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.pending);
        (!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned())
    }
}

/// A conversation has the window of sequence 0, which is `n_ctx_seq`.
fn check_chat_budget(
    prompt_tokens: i32,
    max_tokens: u32,
    n_ctx_seq: i32,
) -> Result<(), LlamaError> {
    let needed = i64::from(prompt_tokens) + i64::from(max_tokens);
    if needed > i64::from(n_ctx_seq) {
        return Err(LlamaError::ContextOverflow(format!(
            "the conversation ({prompt_tokens} tokens) plus room for a {max_tokens}-token answer \
             does not fit the {n_ctx_seq}-token context window. Start a new chat, or raise the \
             context size (or lower Photos in parallel) in the plugin settings."
        )));
    }
    Ok(())
}

/// What one photo's prompt is made of, in tokens.
#[derive(Debug, Clone, Copy)]
struct PromptSize {
    /// The pinned run-constant part (system prompt, keyword taxonomy, catalog
    /// vocabulary). Zero when the prompt could not be split and was evaluated
    /// whole, in which case all of its text counts as `text`.
    fixed: i32,
    /// Every text token, `fixed` included.
    text: i32,
    /// The photo, as the projector encodes it. A fixed count for Gemma; for
    /// Qwen2.5-VL it grows with the image's size, which is why the same photo
    /// costs that model three to four times the tokens.
    image: i32,
}

impl PromptSize {
    fn total(self) -> i64 {
        i64::from(self.text) + i64::from(self.image)
    }
}

/// The output budget a photo actually gets: Max Tokens, clamped to what its
/// window has left after the prompt.
///
/// `n_ctx_seq` is the window *one photo* gets, not the whole cache — see
/// [`ctx_per_seq`]. Max Tokens is a ceiling, not a request for that many
/// tokens: a successful answer needs a few hundred, so refusing every photo
/// whose prompt plus Max Tokens overruns the window failed whole runs before
/// the model was ever asked (issue #490). Only a prompt that leaves less than
/// [`MIN_OUTPUT_TOKENS`] is refused, and the error names what actually fills
/// the window.
fn fit_output_budget(
    prompt: PromptSize,
    max_tokens: u32,
    n_ctx_seq: i32,
) -> Result<u32, LlamaError> {
    let room = i64::from(n_ctx_seq) - prompt.total() - i64::from(OUTPUT_SAFETY_MARGIN);
    let requested = max_tokens.max(1);
    if room >= i64::from(requested) {
        return Ok(requested);
    }
    // An explicitly small Max Tokens is the user's call; only the clamp is
    // held to the minimum.
    if room >= i64::from(MIN_OUTPUT_TOKENS.min(requested)) {
        return Ok(u32::try_from(room).unwrap_or(requested));
    }
    Err(LlamaError::ContextOverflow(overflow_message(
        prompt, room, n_ctx_seq,
    )))
}

/// Why a photo's prompt does not leave room for an answer, naming the part
/// that is large. The keyword taxonomy is the lever only when the text is what
/// fills the window; with Qwen2.5-VL it is usually the photo.
fn overflow_message(prompt: PromptSize, room: i64, n_ctx_seq: i32) -> String {
    let total = prompt.total();
    let left = room.max(0);
    let head = format!(
        "this photo's prompt is {total} tokens, which leaves {left} of the {n_ctx_seq} tokens \
         each photo gets of the context window for the answer (at least {MIN_OUTPUT_TOKENS} \
         are needed)."
    );
    if i64::from(prompt.image) >= i64::from(prompt.text) {
        format!(
            "{head} The photo itself takes {} of them: this model spends more tokens on a larger \
             image. Raise Context size in Plug-in Manager (or set Photos in parallel to 1), or \
             choose a smaller export size.",
            prompt.image
        )
    } else {
        let fixed = if prompt.fixed > 0 {
            format!(
                " ({} of them the system prompt, keyword taxonomy and catalog vocabulary)",
                prompt.fixed
            )
        } else {
            String::new()
        };
        format!(
            "{head} The text takes {}{fixed}. Raise Context size in Plug-in Manager (or set \
             Photos in parallel to 1), shrink the keyword taxonomy, or set Catalog vocabulary to \
             Automatic.",
            prompt.text
        )
    }
}

/// DRY sampler settings; see [`WorkerState::build_sampler`].
const DRY_MULTIPLIER: f32 = 0.8;
const DRY_BASE: f32 = 1.75;
const DRY_ALLOWED_LENGTH: i32 = 2;
/// How far back a repeat is looked for, in tokens: longer than any loop
/// period worth catching, short enough to cost nothing per token.
const DRY_PENALTY_LAST_N: i32 = 1024;

/// How the grammar lays out JSON: on one line, with the separators models
/// write most often. llguidance otherwise allows any run of spaces, tabs and
/// newlines between tokens, and an unbounded run of whitespace is one of the
/// ways constrained decoding loops (the multi-line Qwen2.5-VL answers of issue
/// #490 broke off at line 722). Compact output is also fewer tokens.
fn compact_json_options() -> serde_json::Value {
    serde_json::json!({
        "whitespace_flexible": false,
        "item_separator": ", ",
        "key_separator": ": ",
    })
}

/// The llguidance parser that constrains an answer to `schema`, laid out as
/// [`compact_json_options`] says unless the schema sets its own `x-guidance`.
fn json_parser(
    tok_env: &toktrie::TokEnv,
    schema: &serde_json::Value,
) -> Result<llguidance::TokenParser, LlamaError> {
    let factory = llguidance::ParserFactory::new_simple(tok_env)
        .map_err(|e| LlamaError::Prompt(format!("grammar setup failed: {e}")))?;
    let mut schema = schema.clone();
    if let Some(object) = schema.as_object_mut() {
        object
            .entry("x-guidance")
            .or_insert_with(compact_json_options);
    }
    let grammar = llguidance::api::TopLevelGrammar::from_json_schema(schema);
    // `Matcher::new` swallows a failed parser into a poisoned matcher that
    // rejects every token, which surfaces much later as a baffling "byte '{'
    // fails parse". Fail here, with the schema's actual error.
    factory.create_parser(grammar).map_err(|e| {
        LlamaError::Prompt(format!(
            "the response schema is not usable as a grammar: {e}"
        ))
    })
}

/// Image tokens in a tokenized prompt: every chunk that is not text.
fn image_tokens(chunks: &MtmdInputChunks) -> i32 {
    let mut total = 0usize;
    for index in 0..chunks.len() {
        if let Some(chunk) = chunks.get(index) {
            if !matches!(chunk.chunk_type(), MtmdInputChunkType::Text) {
                total += chunk.n_tokens();
            }
        }
    }
    i32::try_from(total).unwrap_or(i32::MAX)
}

/// `LlamaError` is not `Clone` by design (it wraps opaque native failures), but
/// a whole-batch failure has to be reported against every request in it.
fn clone_err(e: &LlamaError) -> LlamaError {
    match e {
        LlamaError::ContextOverflow(m) => LlamaError::ContextOverflow(m.clone()),
        LlamaError::Prompt(m) => LlamaError::Prompt(m.clone()),
        LlamaError::Image(m) => LlamaError::Image(m.clone()),
        LlamaError::ModelNotFound(m) => LlamaError::ModelNotFound(m.clone()),
        LlamaError::Load(m) => LlamaError::Load(m.clone()),
        LlamaError::Inference(m) => LlamaError::Inference(m.clone()),
        LlamaError::Shutdown => LlamaError::Shutdown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(ids: &[i32]) -> Vec<Held> {
        ids.iter().map(|&id| Held::Token(LlamaToken(id))).collect()
    }

    fn image(id: &str) -> Held {
        Held::Image {
            id: id.into(),
            positions: 10,
        }
    }

    #[test]
    fn the_next_turn_shares_what_it_repeats() {
        // The held answer (4, 5) is repeated as 4, 6: shared up to 4.
        let held = tokens(&[1, 2, 3, 4, 5]);
        let next = tokens(&[1, 2, 3, 4, 6, 7]);
        assert_eq!(shared_prefix(&held, &next), (4, 4));

        // An image counts its positions, and a different image ends the run.
        let mut held = tokens(&[1, 2]);
        held.push(image("a"));
        held.extend(tokens(&[3]));
        let mut next = held.clone();
        next.extend(tokens(&[8, 9]));
        assert_eq!(shared_prefix(&held, &next), (4, 13));
        next[2] = image("b");
        assert_eq!(shared_prefix(&held, &next), (2, 2));

        // The same prompt again: the last token is evaluated anew, for its
        // logits.
        let same = tokens(&[1, 2, 3]);
        assert_eq!(shared_prefix(&same, &same), (2, 2));
        assert_eq!(shared_prefix(&[], &tokens(&[1])), (0, 0));
    }

    #[test]
    fn utf8_stream_holds_a_character_split_across_tokens() {
        let mut stream = Utf8Stream::default();
        let bytes = "ä!".as_bytes();
        assert_eq!(stream.push(&bytes[..1]), None);
        assert_eq!(stream.push(&bytes[1..]).as_deref(), Some("ä!"));
        assert_eq!(stream.finish(), None);
    }

    #[test]
    fn utf8_stream_renders_invalid_bytes_like_the_final_text() {
        let raw = [b'a', 0xFF, b'b', 0xE2, 0x82];
        let mut stream = Utf8Stream::default();
        let mut streamed = String::new();
        for byte in raw {
            streamed.push_str(&stream.push(&[byte]).unwrap_or_default());
        }
        streamed.push_str(&stream.finish().unwrap_or_default());
        assert_eq!(streamed, String::from_utf8_lossy(&raw));
    }

    #[test]
    fn chat_budget_names_the_way_out() {
        assert!(check_chat_budget(1000, 1000, 2000).is_ok());
        let err = check_chat_budget(1500, 1000, 2000).unwrap_err().to_string();
        assert!(err.contains("Start a new chat"), "{err}");
    }

    /// A prompt of `text` text tokens (`fixed` of them pinned) and `image`
    /// image tokens.
    fn prompt(fixed: i32, text: i32, image: i32) -> PromptSize {
        PromptSize { fixed, text, image }
    }

    #[test]
    fn max_tokens_that_fit_are_left_alone() {
        assert_eq!(
            fit_output_budget(prompt(1000, 1200, 300), 2048, 8192).unwrap(),
            2048
        );
    }

    /// Issue #490: a 4635-token prompt and Max Tokens 6144 in an 8192 window
    /// failed every photo before the model was asked, though an answer needs
    /// a few hundred tokens. Now the answer gets the rest of the window.
    #[test]
    fn max_tokens_that_do_not_fit_are_clamped_to_the_rest_of_the_window() {
        let budget = fit_output_budget(prompt(900, 1000, 3635), 6144, 8192).unwrap();
        assert_eq!(budget, 8192 - 4635 - OUTPUT_SAFETY_MARGIN);
    }

    #[test]
    fn the_clamp_is_exact_at_the_boundary() {
        let fits = 4096 - 3000 - i32::try_from(OUTPUT_SAFETY_MARGIN).unwrap();
        let fits = u32::try_from(fits).unwrap();
        assert_eq!(
            fit_output_budget(prompt(0, 3000, 0), fits, 4096).unwrap(),
            fits
        );
        assert_eq!(
            fit_output_budget(prompt(0, 3000, 0), fits + 1, 4096).unwrap(),
            fits
        );
    }

    #[test]
    fn a_prompt_that_leaves_too_little_room_is_refused_before_any_decode() {
        let left = MIN_OUTPUT_TOKENS - 1;
        let total = 8192 - i32::try_from(OUTPUT_SAFETY_MARGIN + left).unwrap();
        let err = fit_output_budget(prompt(0, total, 0), 2048, 8192).unwrap_err();
        assert!(matches!(err, LlamaError::ContextOverflow(_)));
        assert!(
            err.to_string().contains("8192 tokens each photo gets"),
            "{err}"
        );
        // One more token of room and it runs, clamped.
        let total = total - 1;
        assert_eq!(
            fit_output_budget(prompt(0, total, 0), 2048, 8192).unwrap(),
            MIN_OUTPUT_TOKENS
        );
    }

    /// A Max Tokens the user set below the minimum is theirs to set; only the
    /// clamp is held to it.
    #[test]
    fn a_small_max_tokens_is_not_raised() {
        assert_eq!(
            fit_output_budget(prompt(0, 1000, 0), 100, 4096).unwrap(),
            100
        );
    }

    /// Qwen2.5-VL spends thousands of tokens on a photo that costs Gemma a few
    /// hundred: that is the image, and the keyword taxonomy is not the lever.
    #[test]
    fn an_overflow_names_the_image_when_the_image_fills_the_window() {
        let err = fit_output_budget(prompt(600, 800, 7300), 2048, 8192)
            .unwrap_err()
            .to_string();
        assert!(err.contains("The photo itself takes 7300"), "{err}");
        assert!(err.contains("export size"), "{err}");
        assert!(!err.contains("taxonomy"), "{err}");
    }

    #[test]
    fn an_overflow_names_the_taxonomy_when_the_text_fills_the_window() {
        let err = fit_output_budget(prompt(7000, 7700, 300), 2048, 8192)
            .unwrap_err()
            .to_string();
        assert!(err.contains("The text takes 7700 (7000 of them"), "{err}");
        assert!(err.contains("keyword taxonomy"), "{err}");
    }

    /// The bug behind #316: the KV cache is split per sequence, so budgeting
    /// against the undivided `n_ctx` promises a photo roughly `n_seq_max` times
    /// the room it has, and the overrun only surfaces mid-decode as
    /// `NoKvCacheSlot`.
    #[test]
    fn context_is_divided_between_sequences() {
        assert_eq!(ctx_per_seq(8192, 1), 8192);
        assert_eq!(ctx_per_seq(8192, 2), 4096);
        // Rounded down to llama.cpp's 256 boundary, never up: 2730 -> 2560.
        assert_eq!(ctx_per_seq(8192, 3), 2560);
    }

    #[test]
    fn a_budget_that_fits_the_whole_cache_is_still_clamped_to_one_sequence() {
        // 8192 total, two photos at once: 4096 each. A 2000-token prompt asking
        // for 4096 output fits the cache and not the sequence.
        let per_seq = i32::try_from(ctx_per_seq(8192, 2)).unwrap();
        assert_eq!(
            fit_output_budget(prompt(1500, 2000, 0), 4096, 8192).unwrap(),
            4096
        );
        assert_eq!(
            fit_output_budget(prompt(1500, 2000, 0), 4096, per_seq).unwrap(),
            4096 - 2000 - OUTPUT_SAFETY_MARGIN
        );
    }

    #[test]
    fn parallelism_is_capped_by_what_the_context_can_be_split_into() {
        // The shipped defaults: 8192 tokens, two photos at once.
        assert_eq!(parallel_that_fits(8192, 2), 2);
        assert_eq!(ctx_per_seq(8192, parallel_that_fits(8192, 2)), 4096);
        // Asking for more than the context can serve is reduced, not honoured.
        assert_eq!(parallel_that_fits(8192, 8), 2);
        assert_eq!(parallel_that_fits(32768, 8), 8);
        // Never below one, however small the context.
        assert_eq!(parallel_that_fits(1024, 4), 1);
        assert_eq!(parallel_that_fits(8192, 0), 1);
    }

    /// Whether the grammar for `schema` accepts `answer` as a complete
    /// answer, fed one byte per token.
    fn grammar_accepts(schema: &serde_json::Value, answer: &str) -> bool {
        let env = toktrie::ApproximateTokEnv::single_byte_env();
        let parser = json_parser(&env, schema).expect("schema compiles");
        let mut matcher = llguidance::Matcher::new(Ok(parser));
        let tokens: Vec<u32> = answer.bytes().map(u32::from).collect();
        matcher.consume_tokens(&tokens).is_ok()
            && !matcher.is_error()
            && matcher.is_accepting().unwrap_or(false)
    }

    fn caption_schema() -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "caption": {"type": "string", "maxLength": 12},
                "keywords": {"type": "array", "items": {"type": "string"}, "maxItems": 2},
            },
            "required": ["caption", "keywords"],
        })
    }

    #[test]
    fn the_grammar_takes_one_line_of_json() {
        let schema = caption_schema();
        assert!(grammar_accepts(
            &schema,
            r#"{"caption": "A dune.", "keywords": ["sand", "sky"]}"#
        ));
        // No run of whitespace or newlines to loop in.
        assert!(!grammar_accepts(
            &schema,
            "{\n  \"caption\": \"A dune.\",\n  \"keywords\": [\"sand\"]\n}"
        ));
    }

    #[test]
    fn the_grammar_enforces_length_and_item_bounds() {
        let schema = caption_schema();
        assert!(!grammar_accepts(
            &schema,
            r#"{"caption": "A dune, a dune, a dune.", "keywords": []}"#
        ));
        assert!(!grammar_accepts(
            &schema,
            r#"{"caption": "A dune.", "keywords": ["a", "b", "c"]}"#
        ));
    }

    /// Issue #528: what `lrg_providers::schema` relies on to keep a model from
    /// answering a request for keywords with none.
    #[test]
    fn the_grammar_enforces_lower_bounds() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "keywords": {
                    "type": "array", "minItems": 1, "maxItems": 100,
                    "items": {
                        "type": "object",
                        "properties": {
                            "category": {"type": "string", "enum": ["People", "Plants"]},
                            "items": {
                                "type": "array", "minItems": 1, "maxItems": 100,
                                "items": {
                                    "type": "array", "minItems": 1, "maxItems": 100,
                                    "items": {"type": "string", "minLength": 1, "maxLength": 100},
                                },
                            },
                        },
                        "required": ["category", "items"],
                        "additionalProperties": false,
                    },
                },
            },
            "required": ["keywords"],
        });
        assert!(grammar_accepts(
            &schema,
            r#"{"keywords": [{"category": "Plants", "items": [["Tree"]]}]}"#
        ));
        for empty in [
            r#"{"keywords": []}"#,
            r#"{"keywords": [{"category": "Plants", "items": []}]}"#,
            r#"{"keywords": [{"category": "Plants", "items": [[]]}]}"#,
            r#"{"keywords": [{"category": "Plants", "items": [[""]]}]}"#,
        ] {
            assert!(!grammar_accepts(&schema, empty), "{empty}");
        }
    }

    /// A schema that brings its own layout keeps it.
    #[test]
    fn a_schema_with_its_own_layout_keeps_it() {
        let mut schema = caption_schema();
        schema["x-guidance"] = serde_json::json!({"whitespace_flexible": true});
        assert!(grammar_accepts(
            &schema,
            "{\n\"caption\": \"A dune.\",\n\"keywords\": []\n}"
        ));
    }

    #[test]
    fn a_context_other_than_the_requested_one_is_named() {
        assert_eq!(context_size_note(16384, 16384, 131_072), None);
        let smaller = context_size_note(16384, 8192, 131_072).unwrap();
        assert!(
            smaller.contains("requested n_ctx=16384, effective n_ctx=8192 because"),
            "{smaller}"
        );
        let padded = context_size_note(10000, 10240, 131_072).unwrap();
        assert!(padded.contains("rounds the context up"), "{padded}");
        let past_training = context_size_note(65536, 65536, 32768).unwrap();
        assert!(past_training.contains("trained on"), "{past_training}");
    }

    #[test]
    fn every_sequence_keeps_a_usable_window() {
        for n_ctx in [4096u32, 8192, 16384, 32768, 131_072] {
            for requested in 1..=16u32 {
                let n_seq_max = parallel_that_fits(n_ctx, requested);
                assert!(n_seq_max >= 1);
                let per_seq = ctx_per_seq(n_ctx, n_seq_max);
                assert!(
                    per_seq >= n_ctx.min(MIN_CTX_PER_SEQ),
                    "n_ctx={n_ctx} requested={requested} left {per_seq} per photo"
                );
            }
        }
    }
}
