//! The provider that talks to a local engine ([`crate::local`]) instead of an
//! HTTP endpoint.
//!
//! Two things make it different from the REST providers, and both come from
//! owning the inference loop:
//!
//! * the prompt is handed over pre-split, so an engine that can pin the
//!   run-constant half in its KV cache does not re-prefill it per photo;
//! * [`LlmProvider::generate_metadata_batch`] is a real batch — every photo in
//!   one call goes to the engine together, instead of the sequential loop the
//!   default impl provides.
//!
//! This is backend-agnostic and serves both local backends: llama.cpp
//! (`lrg-llama`) and MLX (`lrg-mlx`). Neither is a dependency here, or anywhere
//! in this crate — the engine arrives as a `dyn LocalEngine` built by
//! `lrg-api`, and the only thing the provider knows about which one it got is
//! the [`LocalProvider::backend`] label it reports in logs.
//!
//! The two do differ in what the split prompt buys: llama.cpp genuinely pins
//! the prefix, while the MLX sidecar re-prefills it per photo (see
//! `lrg_mlx`'s module docs). Sending the prompt pre-split regardless keeps the
//! ordering correct for both.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::custom_fields::read_answers;
use crate::edit_recipe::{normalize_edit_recipe, openai_edit_recipe_schema};
use crate::image_encode::image_to_rgb;
use crate::keyword_taxonomy::KeywordLeafEncoding;
use crate::local::{FinishReason, LocalImage, LocalRequest, LocalResponse, SharedLocalEngine};
use crate::normalize::{alt_text_from, join_warnings, missing_field_warning, normalize_keywords};
use crate::prompts::{
    prepare_edit_system_prompt, prepare_edit_user_prompt_split, prepare_system_prompt,
    prepare_user_prompt_split,
};
use crate::provider::LlmProvider;
use crate::schema::{bounded_for_constrained_decoding, prepare_response_structure};
use crate::types::{
    EditGenerationRequest, EditGenerationResponse, MetadataGenerationRequest,
    MetadataGenerationResponse,
};

const DEFAULT_MAX_TOKENS: u32 = 2048;

pub struct LocalProvider {
    engine: SharedLocalEngine,
    /// Which local backend produced `engine`, as reported by
    /// [`LlmProvider::name`]. A label: it appears in the indexing logs so a
    /// run can be attributed to the right backend.
    backend: &'static str,
    /// Whether the metadata schema gets upper bounds on its strings and lists
    /// ([`bounded_for_constrained_decoding`]). llama.cpp decodes against the
    /// schema through llguidance, which enforces them; the MLX sidecar's
    /// grammar library has not been checked against `maxLength`, so it keeps
    /// the schema it was tested with.
    bound_output: bool,
}

impl LocalProvider {
    #[must_use]
    pub fn llamacpp(engine: SharedLocalEngine) -> Self {
        LocalProvider {
            engine,
            backend: "llamacpp",
            bound_output: true,
        }
    }

    #[must_use]
    pub fn mlx(engine: SharedLocalEngine) -> Self {
        LocalProvider {
            engine,
            backend: "mlx",
            bound_output: false,
        }
    }

    /// Translate one metadata request into engine form. Kept separate from
    /// dispatch so the single and batch paths cannot drift apart.
    fn build_local_request(
        &self,
        request: &MetadataGenerationRequest,
    ) -> Result<LocalRequest, String> {
        let image = if request.image_data.is_empty() {
            None
        } else {
            let (width, height, rgb) =
                image_to_rgb(&request.image_data).map_err(|e| e.to_string())?;
            Some(LocalImage { width, height, rgb })
        };
        let split = prepare_user_prompt_split(request);
        let schema = prepare_response_structure(request);
        let schema = if self.bound_output {
            bounded_for_constrained_decoding(&schema)
        } else {
            schema
        };
        Ok(LocalRequest {
            system_prompt: prepare_system_prompt(request),
            stable_prompt: split.stable,
            per_photo_prompt: split.per_photo,
            image,
            schema: Some(schema),
            max_tokens: request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            temperature: request.temperature as f32,
        })
    }

    fn metadata_from_text(
        backend: &str,
        request: &MetadataGenerationRequest,
        output: &LocalResponse,
    ) -> MetadataGenerationResponse {
        let prompt_tokens = output.prompt_tokens;
        let completion_tokens = output.completion_tokens;
        let parsed = match parse_answer(backend, &request.uuid, output) {
            Ok(parsed) => parsed,
            Err(message) => return fail_after(&request.uuid, message, output),
        };

        let keywords = normalize_keywords(
            &parsed.get("keywords").cloned().unwrap_or(json!([])),
            request.keyword_categories.as_ref(),
            KeywordLeafEncoding::for_request(request.bilingual_keywords, request.generate_aliases),
        );
        let field = |name: &str, wanted: bool| {
            wanted
                .then(|| parsed.get(name).and_then(Value::as_str).map(str::to_string))
                .flatten()
        };
        let caption = field("caption", request.generate_caption);
        let alt_text = alt_text_from(&parsed, request.generate_alt_text);
        let (custom_fields, custom_fields_warning) = read_answers(&request.custom_fields, &parsed);
        let title = field("title", request.generate_title);
        // A requested field the model did not return is a degraded
        // success, not a success: see `missing_field_warning`. This matters
        // more here than for the cloud providers — a small local model is the
        // most likely of the five to silently drop a field.
        let warning = missing_field_warning(
            request,
            Some(&keywords),
            caption.as_ref(),
            title.as_ref(),
            alt_text.as_ref(),
        );
        MetadataGenerationResponse {
            uuid: request.uuid.clone(),
            success: true,
            keywords: Some(keywords),
            caption,
            title,
            alt_text,
            custom_fields,
            input_tokens: prompt_tokens,
            output_tokens: completion_tokens,
            error: None,
            warning: join_warnings(warning, custom_fields_warning),
        }
    }
}

#[async_trait]
impl LlmProvider for LocalProvider {
    fn name(&self) -> &'static str {
        self.backend
    }

    fn preferred_batch_size(&self) -> usize {
        self.engine.preferred_batch_size()
    }

    async fn generate_metadata(
        &self,
        request: &MetadataGenerationRequest,
    ) -> MetadataGenerationResponse {
        let mut responses = self
            .generate_metadata_batch(std::slice::from_ref(request))
            .await;
        responses.pop().unwrap_or_else(|| {
            fail(
                &request.uuid,
                "the local model returned no response".to_string(),
            )
        })
    }

    /// The batch path proper: one engine call for the whole group, so the
    /// pinned prefix is evaluated once and the photos decode in parallel
    /// sequences.
    async fn generate_metadata_batch(
        &self,
        requests: &[MetadataGenerationRequest],
    ) -> Vec<MetadataGenerationResponse> {
        // Requests that fail to convert (an undecodable image, say) never reach
        // the engine, but must still occupy their slot in the response so the
        // caller can zip results back to photos.
        let mut local_requests = Vec::with_capacity(requests.len());
        let mut conversion_errors: Vec<Option<String>> = Vec::with_capacity(requests.len());
        for request in requests {
            match self.build_local_request(request) {
                Ok(local) => {
                    local_requests.push(local);
                    conversion_errors.push(None);
                }
                Err(e) => conversion_errors.push(Some(e)),
            }
        }

        let mut engine_results = self.engine.generate(local_requests).await.into_iter();

        requests
            .iter()
            .zip(conversion_errors)
            .map(|(request, conversion_error)| {
                if let Some(e) = conversion_error {
                    return fail(&request.uuid, e);
                }
                match engine_results.next() {
                    Some(Ok(output)) => {
                        // `prefix_reused` exists only here — it is not part of
                        // `MetadataGenerationResponse`. It is the one signal
                        // that says whether the run-constant half of the
                        // prompt (system prompt, keyword taxonomy) is being
                        // re-prefilled for every photo, which silently turns
                        // prefill into the dominant per-photo cost. The MLX
                        // sidecar always reports false; llama.cpp reporting
                        // false means its prefix cache did not engage.
                        log::debug!(
                            "local engine: prompt={} completion={} prefix_reused={}",
                            output.prompt_tokens,
                            output.completion_tokens,
                            output.prefix_reused
                        );
                        Self::metadata_from_text(self.backend, request, &output)
                    }
                    Some(Err(e)) => fail(&request.uuid, e),
                    None => fail(
                        &request.uuid,
                        "the local model returned no response".to_string(),
                    ),
                }
            })
            .collect()
    }

    async fn generate_edit_recipe(
        &self,
        request: &EditGenerationRequest,
    ) -> EditGenerationResponse {
        let image = if request.image_data.is_empty() {
            None
        } else {
            match image_to_rgb(&request.image_data) {
                Ok((width, height, rgb)) => Some(LocalImage { width, height, rgb }),
                Err(e) => return fail_edit(&request.uuid, e.to_string()),
            }
        };
        let split = prepare_edit_user_prompt_split(request);
        let local = LocalRequest {
            system_prompt: prepare_edit_system_prompt(request),
            stable_prompt: split.stable,
            per_photo_prompt: split.per_photo,
            image,
            schema: Some(openai_edit_recipe_schema(request.is_raw).clone()),
            max_tokens: request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            temperature: request.temperature as f32,
        };

        let output = match self.engine.generate(vec![local]).await.pop() {
            Some(Ok(output)) => output,
            Some(Err(e)) => return fail_edit(&request.uuid, e),
            None => {
                return fail_edit(
                    &request.uuid,
                    "the local model returned no response".to_string(),
                )
            }
        };

        let parsed = match parse_answer(self.backend, &request.uuid, &output) {
            Ok(parsed) => parsed,
            Err(message) => {
                return EditGenerationResponse {
                    input_tokens: output.prompt_tokens,
                    output_tokens: output.completion_tokens,
                    ..fail_edit(&request.uuid, message)
                }
            }
        };

        EditGenerationResponse {
            uuid: request.uuid.clone(),
            success: true,
            recipe: Some(normalize_edit_recipe(&parsed, request.is_raw)),
            input_tokens: output.prompt_tokens,
            output_tokens: output.completion_tokens,
            error: None,
            warning: None,
            guardrail_reasons: Vec::new(),
        }
    }

    async fn generate_text(
        &self,
        _model: Option<&str>,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Option<String> {
        // The model is whichever GGUF is loaded; there is nothing to select.
        let local = LocalRequest {
            system_prompt: system_prompt.to_string(),
            // The caller's prompt is one blob with no stable/volatile split, so
            // treat all of it as run-constant: consecutive chunks of a keyword
            // clustering run share a long preamble and differ only at the end,
            // which the engine's own prefix matching still exploits.
            stable_prompt: user_prompt.to_string(),
            per_photo_prompt: String::new(),
            image: None,
            schema: None,
            max_tokens: 4096,
            temperature: 0.1,
        };
        match self.engine.generate(vec![local]).await.pop() {
            Some(Ok(output)) => Some(output.text),
            Some(Err(e)) => {
                log::warn!("local model text generation failed: {e}");
                None
            }
            None => None,
        }
    }

    async fn list_available_models(&self) -> Vec<String> {
        vec![self.engine.model_name()]
    }
}

/// The model's answer as JSON, or what to tell the user about it.
///
/// Why the answer ended decides the advice (issue #490): every parse error used
/// to say "raise Max Tokens", which helps an answer that ran out of room and
/// only lengthens one that was looping. At debug level the start and end of
/// the raw answer are logged, so the next report can be read straight off the
/// log; never at info, where a few thousand photos would flood it.
fn parse_answer(backend: &str, uuid: &str, output: &LocalResponse) -> Result<Value, String> {
    let tokens = output.completion_tokens;
    if output.finish == FinishReason::Repetition {
        // Checked before parsing: the engine stopped the answer partway, so it
        // is never complete JSON.
        log_raw_answer(uuid, output, "stopped while repeating itself");
        // The MLX sidecar always takes the likeliest token when it decodes
        // against a schema, so the slider changes nothing there.
        let temperature = if backend == "mlx" {
            ""
        } else {
            ", or with a slightly higher Temperature"
        };
        return Err(format!(
            "the local model started repeating itself and was stopped after {tokens} tokens, so \
             its answer is incomplete. Raising Max Tokens will not help. Try this photo with \
             another model{temperature}."
        ));
    }
    let error = match serde_json::from_str(output.text.trim()) {
        Ok(parsed) => return Ok(parsed),
        Err(error) => error,
    };
    log_raw_answer(uuid, output, "not valid JSON");
    let prompt = output.prompt_tokens;
    Err(match output.finish {
        FinishReason::Length => format!(
            "the local model's answer was cut off after {tokens} tokens, before its JSON was \
             complete: that was all the room it had (Max Tokens, or what the context window left \
             beside the {prompt}-token prompt). Raise Max Tokens, or Context size in Plug-in \
             Manager. ({error})"
        ),
        FinishReason::ContextFull => format!(
            "the local model's answer filled the context window after {tokens} tokens, before its \
             JSON was complete. Raise Context size in Plug-in Manager, or set Photos in parallel \
             to 1. ({error})"
        ),
        FinishReason::Stop => format!(
            "the local model ended its answer after {tokens} tokens with text that is not valid \
             JSON. Raising Max Tokens will not help; try this photo with another model. ({error})"
        ),
        FinishReason::Unknown | FinishReason::Repetition => format!(
            "the local model returned an answer that could not be parsed as JSON ({} characters, \
             {tokens} tokens). If it ran into Max Tokens, raising it helps; if it was repeating \
             itself, it does not — try another model. ({error})",
            output.text.len()
        ),
    })
}

/// How many characters of a failed answer's start and end the debug log shows.
const RAW_ANSWER_EXCERPT_CHARS: usize = 300;

fn log_raw_answer(uuid: &str, output: &LocalResponse, why: &str) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let (head, tail) = excerpt(&output.text, RAW_ANSWER_EXCERPT_CHARS);
    log::debug!(
        "local model answer for {uuid} is {why} ({:?}, prompt={} completion={} tokens, {} \
         characters): starts {head:?} … ends {tail:?}",
        output.finish,
        output.prompt_tokens,
        output.completion_tokens,
        output.text.len(),
    );
}

/// The first and last `n` characters of `text`; the whole text and an empty
/// tail when it is no longer than `2 * n`. Counts characters, never bytes, so
/// a cut never lands inside one.
fn excerpt(text: &str, n: usize) -> (String, String) {
    let count = text.chars().count();
    if count <= 2 * n {
        return (text.to_string(), String::new());
    }
    let head = text.chars().take(n).collect();
    let tail = text.chars().skip(count - n).collect();
    (head, tail)
}

/// A failed photo that still reports the tokens it cost, so the run's token
/// line counts what failures spent instead of `in=0 out=0`.
fn fail_after(uuid: &str, error: String, output: &LocalResponse) -> MetadataGenerationResponse {
    MetadataGenerationResponse {
        input_tokens: output.prompt_tokens,
        output_tokens: output.completion_tokens,
        ..fail(uuid, error)
    }
}

fn fail(uuid: &str, error: String) -> MetadataGenerationResponse {
    MetadataGenerationResponse {
        uuid: uuid.to_string(),
        success: false,
        error: Some(error),
        ..Default::default()
    }
}

fn fail_edit(uuid: &str, error: String) -> EditGenerationResponse {
    EditGenerationResponse {
        uuid: uuid.to_string(),
        success: false,
        error: Some(error),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::{LocalEngine, LocalResponse};
    use std::sync::{Arc, Mutex};

    /// Records what the provider hands the engine and replays canned answers.
    struct FakeEngine {
        seen: Mutex<Vec<LocalRequest>>,
        replies: Mutex<Vec<Result<LocalResponse, String>>>,
    }

    impl FakeEngine {
        fn new(replies: Vec<Result<LocalResponse, String>>) -> Arc<Self> {
            Arc::new(FakeEngine {
                seen: Mutex::new(Vec::new()),
                replies: Mutex::new(replies),
            })
        }
        fn text(body: &str) -> Result<LocalResponse, String> {
            Ok(LocalResponse {
                text: body.to_string(),
                prompt_tokens: 11,
                completion_tokens: 7,
                prefix_reused: true,
                finish: FinishReason::Stop,
            })
        }
    }

    #[async_trait]
    impl LocalEngine for FakeEngine {
        async fn generate(
            &self,
            requests: Vec<LocalRequest>,
        ) -> Vec<Result<LocalResponse, String>> {
            let n = requests.len();
            self.seen.lock().unwrap().extend(requests);
            let mut replies = self.replies.lock().unwrap();
            let take = n.min(replies.len());
            replies.drain(..take).collect()
        }
        fn supports_vision(&self) -> bool {
            true
        }
        fn model_name(&self) -> String {
            "fake.gguf".to_string()
        }
    }

    fn request(uuid: &str) -> MetadataGenerationRequest {
        MetadataGenerationRequest {
            uuid: uuid.to_string(),
            language: "English".to_string(),
            generate_keywords: true,
            generate_caption: true,
            catalog_keywords: Some(vec!["Landscape".to_string()]),
            date_time: Some("2026-08-07".to_string()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn hands_the_engine_a_split_prompt() {
        let engine = FakeEngine::new(vec![FakeEngine::text(r#"{"caption":"a view"}"#)]);
        let provider = LocalProvider::llamacpp(engine.clone());
        let response = provider.generate_metadata(&request("p1")).await;

        assert!(response.success);
        assert_eq!(response.caption.as_deref(), Some("a view"));

        let seen = engine.seen.lock().unwrap();
        let sent = &seen[0];
        assert!(
            sent.stable_prompt.contains("Landscape"),
            "run-constant vocabulary belongs in the pinned half"
        );
        assert!(
            sent.per_photo_prompt.contains("2026-08-07"),
            "per-photo capture time belongs in the volatile half"
        );
        assert!(
            !sent.stable_prompt.contains("2026-08-07"),
            "a per-photo fact in the pinned half would break the cache every photo"
        );
        assert!(sent.schema.is_some(), "decoding must be schema-constrained");
    }

    #[tokio::test]
    async fn batches_every_photo_into_a_single_engine_call() {
        let engine = FakeEngine::new(vec![
            FakeEngine::text(r#"{"caption":"one"}"#),
            FakeEngine::text(r#"{"caption":"two"}"#),
            FakeEngine::text(r#"{"caption":"three"}"#),
        ]);
        let provider = LocalProvider::llamacpp(engine.clone());
        let requests = vec![request("p1"), request("p2"), request("p3")];

        let responses = provider.generate_metadata_batch(&requests).await;

        assert_eq!(responses.len(), 3);
        assert_eq!(responses[2].caption.as_deref(), Some("three"));
        assert_eq!(
            engine.seen.lock().unwrap().len(),
            3,
            "all three photos must reach the engine in one batch"
        );
    }

    #[tokio::test]
    async fn a_failed_photo_does_not_shift_the_others() {
        // The middle photo carries an undecodable image, so it never reaches
        // the engine — the remaining replies must still line up correctly.
        let engine = FakeEngine::new(vec![
            FakeEngine::text(r#"{"caption":"one"}"#),
            FakeEngine::text(r#"{"caption":"three"}"#),
        ]);
        let provider = LocalProvider::llamacpp(engine.clone());
        let mut broken = request("p2");
        broken.image_data = b"definitely not an image".to_vec();
        let requests = vec![request("p1"), broken, request("p3")];

        let responses = provider.generate_metadata_batch(&requests).await;

        assert_eq!(responses.len(), 3);
        assert!(responses[0].success);
        assert!(!responses[1].success, "the broken photo must fail");
        assert_eq!(responses[1].uuid, "p2");
        assert!(responses[2].success, "the third photo must still succeed");
        assert_eq!(responses[2].caption.as_deref(), Some("three"));
        assert_eq!(engine.seen.lock().unwrap().len(), 2);
    }

    fn cut_off(finish: FinishReason) -> Result<LocalResponse, String> {
        Ok(LocalResponse {
            text: "{\"caption\": \"truncat".to_string(),
            prompt_tokens: 4635,
            completion_tokens: 3549,
            prefix_reused: true,
            finish,
        })
    }

    async fn error_for(finish: FinishReason) -> MetadataGenerationResponse {
        let engine = FakeEngine::new(vec![cut_off(finish)]);
        LocalProvider::llamacpp(engine)
            .generate_metadata(&request("p1"))
            .await
    }

    /// Each way an answer can end gets its own advice; only running out of
    /// room is helped by more Max Tokens.
    #[tokio::test]
    async fn an_unparseable_answer_says_why_it_ended() {
        let length = error_for(FinishReason::Length).await.error.unwrap();
        assert!(length.contains("cut off after 3549 tokens"), "{length}");
        assert!(length.contains("Raise Max Tokens"), "{length}");

        let full = error_for(FinishReason::ContextFull).await.error.unwrap();
        assert!(full.contains("filled the context window"), "{full}");
        assert!(full.contains("Context size"), "{full}");

        let stop = error_for(FinishReason::Stop).await.error.unwrap();
        assert!(stop.contains("not valid JSON"), "{stop}");
        assert!(stop.contains("will not help"), "{stop}");

        let looped = error_for(FinishReason::Repetition).await.error.unwrap();
        assert!(looped.contains("repeating itself"), "{looped}");
        assert!(!looped.contains("Raise Max Tokens"), "{looped}");

        // Without a reason from the engine, both causes are named.
        let unknown = error_for(FinishReason::Unknown).await.error.unwrap();
        assert!(unknown.contains("Max Tokens"), "{unknown}");
        assert!(unknown.contains("repeating"), "{unknown}");
    }

    /// The run's token line read `in=0 out=0` for every failed photo, hiding
    /// that a loop had spent thousands of tokens on it.
    #[tokio::test]
    async fn a_failed_answer_still_reports_its_tokens() {
        let response = error_for(FinishReason::Length).await;
        assert!(!response.success);
        assert_eq!(
            (response.input_tokens, response.output_tokens),
            (4635, 3549)
        );
    }

    #[test]
    fn the_debug_excerpt_keeps_both_ends_and_whole_characters() {
        assert_eq!(excerpt("short", 300), ("short".to_string(), String::new()));
        let long = format!("{}{}{}", "ä".repeat(5), "x".repeat(20), "ö".repeat(5));
        let (head, tail) = excerpt(&long, 5);
        assert_eq!(head, "äääää");
        assert_eq!(tail, "ööööö");
    }

    /// Issue #490: a loop that ran into the token limit was reported as
    /// "raise Max Tokens", which only made the next loop longer.
    #[tokio::test]
    async fn a_stopped_loop_is_reported_as_a_loop() {
        let engine = FakeEngine::new(vec![Ok(LocalResponse {
            text: "{\"caption\": \"a dune a dune a dune".to_string(),
            prompt_tokens: 1200,
            completion_tokens: 64,
            prefix_reused: true,
            finish: FinishReason::Repetition,
        })]);
        let provider = LocalProvider::llamacpp(engine);
        let response = provider.generate_metadata(&request("p1")).await;

        assert!(!response.success);
        let error = response.error.unwrap();
        assert!(error.contains("repeating itself"), "{error}");
        assert!(error.contains("will not help"), "{error}");
        assert!(error.contains("Temperature"), "{error}");
    }

    /// MLX decodes greedily against a schema, so its advice must not send the
    /// user to a slider that does nothing.
    #[tokio::test]
    async fn a_loop_on_mlx_does_not_suggest_the_temperature() {
        let engine = FakeEngine::new(vec![cut_off(FinishReason::Repetition)]);
        let response = LocalProvider::mlx(engine)
            .generate_metadata(&request("p1"))
            .await;

        let error = response.error.unwrap();
        assert!(error.contains("repeating itself"), "{error}");
        assert!(error.contains("another model."), "{error}");
        assert!(!error.contains("Temperature"), "{error}");
    }

    #[tokio::test]
    async fn llamacpp_decodes_against_a_bounded_schema_and_mlx_does_not() {
        let reply = || FakeEngine::text(r#"{"caption":"a view"}"#);
        let llama = FakeEngine::new(vec![reply()]);
        LocalProvider::llamacpp(llama.clone())
            .generate_metadata(&request("p1"))
            .await;
        let schema = llama.seen.lock().unwrap()[0].schema.clone().unwrap();
        assert!(schema["properties"]["caption"].get("maxLength").is_some());

        let mlx = FakeEngine::new(vec![reply()]);
        LocalProvider::mlx(mlx.clone())
            .generate_metadata(&request("p1"))
            .await;
        let schema = mlx.seen.lock().unwrap()[0].schema.clone().unwrap();
        assert!(schema["properties"]["caption"].get("maxLength").is_none());
    }

    #[tokio::test]
    async fn engine_errors_surface_against_the_right_photo() {
        let engine = FakeEngine::new(vec![Err("context overflow".to_string())]);
        let provider = LocalProvider::llamacpp(engine);
        let response = provider.generate_metadata(&request("p9")).await;

        assert!(!response.success);
        assert_eq!(response.uuid, "p9");
        assert_eq!(response.error.as_deref(), Some("context overflow"));
    }
}
