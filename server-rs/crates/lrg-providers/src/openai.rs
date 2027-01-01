//! Port of `providers/chatgpt.py`, using `reqwest` directly against the
//! OpenAI REST API (`/v1/chat/completions`, `/v1/models`) rather than
//! the `openai` Python SDK.

use std::cmp::Reverse;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::custom_fields::read_answers;
use crate::edit_recipe::{normalize_edit_recipe, openai_edit_recipe_schema};
use crate::image_encode::image_to_base64;
use crate::keyword_taxonomy::KeywordLeafEncoding;
use crate::normalize::{alt_text_from, join_warnings, missing_field_warning, normalize_keywords};
use crate::prompts::{
    prepare_edit_system_prompt, prepare_edit_user_prompt, prepare_system_prompt,
    prepare_user_prompt,
};
use crate::retry::{is_retryable, retry_after, retry_wait, MAX_RETRIES};
use crate::schema::prepare_response_structure;
use crate::schema_strict::make_schema_strict;
use crate::types::{
    EditGenerationRequest, EditGenerationResponse, MetadataGenerationRequest,
    MetadataGenerationResponse, ProviderError, ReasoningEffort,
};

const DEFAULT_MAX_TOKENS: u32 = 2048;
const CACHE_TTL: Duration = Duration::from_secs(3600);
/// Long enough for a reasoning model at a thorough Analysis depth.
const GENERATION_TIMEOUT: Duration = Duration::from_secs(300);

/// OpenAI deprecated `max_tokens` in the Chat Completions API, and the
/// reasoning families reject it outright: "Unsupported parameter:
/// 'max_tokens' is not supported with this model. Use
/// 'max_completion_tokens' instead." (issue #324). Every model this
/// provider offers accepts the new name, so we always send that one.
const TOKEN_LIMIT_FIELD: &str = "max_completion_tokens";

/// The model for text requests that name none: OpenAI's cheapest current
/// model, and its replacement for the retired `gpt-4.1`.
const DEFAULT_TEXT_MODEL: &str = "gpt-6-luna";

/// The oldest GPT version offered for photos.
const OLDEST_VERSION: (u32, u32) = (4, 1);

/// `(major, minor)` of a `gpt-…` id: `gpt-6.3-astra` is `(6, 3)`,
/// `gpt-6-luna` `(6, 0)`. `None` for ids without a plain version number
/// (`gpt-4o`, `gpt-image-…`, the o-series).
fn gpt_version(model: &str) -> Option<(u32, u32)> {
    let version = model.strip_prefix("gpt-")?.split('-').next()?;
    match version.split_once('.') {
        Some((major, minor)) => Some((major.parse().ok()?, minor.parse().ok()?)),
        None => Some((version.parse().ok()?, 0)),
    }
}

/// GPT-5 and later and the o-series are reasoning models: they accept only
/// the default temperature, they take a `reasoning_effort`, and they spend
/// part of the completion budget on hidden reasoning tokens. Read from the
/// version, so that the next generation is not taken for `gpt-4.1`.
pub(crate) fn is_reasoning_model(model: &str) -> bool {
    gpt_version(model).is_some_and(|(major, _)| major >= 5)
        || ["o1", "o3", "o4"]
            .iter()
            .any(|prefix| model.starts_with(prefix))
}

/// Fill in the tuning knobs every chat call shares: the completion-token
/// cap (under the name the model accepts — see [`TOKEN_LIMIT_FIELD`]), the
/// temperature, and reasoning effort.
///
/// A reasoning model gets the plug-in's Analysis depth as its
/// `reasoning_effort`, and room for that reasoning on top of the user's Max
/// Tokens: the hidden reasoning tokens come out of the same budget as the
/// answer. It gets no temperature, as OpenAI asks for models that require the
/// default. `low`, `medium` and `high` are the levels every reasoning model
/// takes; `none` and `minimal` are a 400 on some GPT-6 models. Returns the
/// limit actually sent.
fn apply_model_tuning(
    body: &mut Value,
    model: &str,
    temperature: f64,
    effort: ReasoningEffort,
    max_tokens: u32,
) -> u32 {
    let limit = if is_reasoning_model(model) {
        body["reasoning_effort"] = json!(effort.as_str());
        max_tokens.saturating_add(effort.thinking_headroom())
    } else {
        body["temperature"] = json!(temperature);
        max_tokens
    };
    body[TOKEN_LIMIT_FIELD] = json!(limit);
    limit
}

/// The user-facing explanation for `finish_reason == "length"`.
fn length_error(model: &str, max_tokens: u32) -> String {
    let mut msg = format!(
        "OpenAI stopped before finishing the response because the token limit was reached ({TOKEN_LIMIT_FIELD}={max_tokens}). Please raise the Max Tokens setting in the plugin (General tab → AI Model section) — try 4096 or higher."
    );
    if is_reasoning_model(model) {
        msg.push_str(
            " Models that reason (GPT-5 and later, the o-series) also spend part of that budget on internal reasoning (the limit above already includes extra room for it); a lower Analysis depth leaves more of it for the answer.",
        );
    }
    msg
}

/// OpenAI's 429 for an account without credit, unlike its rate limits.
fn credit_is_used_up(error: &Value) -> bool {
    ["code", "type"]
        .iter()
        .any(|key| error[*key].as_str() == Some("insufficient_quota"))
}

fn error_message(status: u16, error: Option<&Value>) -> String {
    match error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    {
        Some(message) => message.to_string(),
        None => format!("OpenAI answered HTTP {status}. Try again in a few minutes."),
    }
}

/// The JSON a structured answer holds, or why there is none.
fn read_answer(choice: &Value, model: &str, max_tokens: u32) -> Result<Value, String> {
    let message = &choice["message"];
    if let Some(refusal) = message["refusal"].as_str().filter(|r| !r.is_empty()) {
        return Err(format!(
            "OpenAI declined to answer for this photo: {refusal}"
        ));
    }
    match choice["finish_reason"].as_str().unwrap_or("") {
        "stop" => {}
        "length" => return Err(length_error(model, max_tokens)),
        "content_filter" => {
            return Err("OpenAI's content filter stopped the answer for this photo.".to_string())
        }
        "" => return Err("OpenAI sent an answer without a result. Try again.".to_string()),
        other => return Err(format!("OpenAI generation failed: {other}")),
    }
    let content = message["content"]
        .as_str()
        .ok_or_else(|| "Empty response content from OpenAI".to_string())?;
    serde_json::from_str(content).map_err(|e| format!("JSON parsing error: {e}"))
}

const BLOCKED_SUBSTRINGS: [&str; 11] = [
    "-instruct",
    "-audio",
    "-realtime",
    "-transcribe",
    "-tts",
    "-search",
    "-moderation",
    "-codex",
    "-chat",
    "-cyber",
    "-healthcare",
];

fn snapshot_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-(\d{4}-\d{2}-\d{2}|\d{4})$").unwrap())
}

/// The ids of `/v1/models` that can describe a photo, newest version first.
/// Chosen by version rather than by a list of families, so a new generation
/// shows up without a release.
fn photo_models<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut models: Vec<&str> = ids
        .filter(|id| gpt_version(id).is_some_and(|v| v >= OLDEST_VERSION))
        .filter(|id| !BLOCKED_SUBSTRINGS.iter().any(|s| id.contains(s)))
        .filter(|id| !snapshot_re().is_match(id))
        .collect();
    models.sort_by_key(|id| (Reverse(gpt_version(id)), *id));
    models.into_iter().map(str::to_string).collect()
}

type ModelCache = std::collections::HashMap<String, (Instant, Vec<String>)>;

/// In-memory 1h cache keyed by api_key, matching the Python module-level cache.
static MODEL_CACHE: OnceLock<Mutex<ModelCache>> = OnceLock::new();

fn model_cache() -> &'static Mutex<ModelCache> {
    MODEL_CACHE.get_or_init(|| Mutex::new(ModelCache::new()))
}

pub struct OpenAiProvider {
    client: reqwest::Client,
    api_key: String,
}

impl OpenAiProvider {
    pub fn new(api_key: String) -> Self {
        OpenAiProvider {
            client: reqwest::Client::new(),
            api_key,
        }
    }

    pub fn is_available(&self) -> bool {
        !self.api_key.is_empty()
    }

    /// POST a chat request and read the JSON answer. A busy or rate-limited
    /// API and a failed connection are retried up to [`MAX_RETRIES`] times; an
    /// account without credit is not, since waiting does not fill it.
    async fn post_chat(&self, body: &Value) -> Result<Value, String> {
        let mut attempt = 0;
        loop {
            let response = match self
                .client
                .post("https://api.openai.com/v1/chat/completions")
                .bearer_auth(&self.api_key)
                .json(body)
                .timeout(GENERATION_TIMEOUT)
                .send()
                .await
            {
                Ok(response) => response,
                Err(e) if e.is_connect() && attempt < MAX_RETRIES => {
                    attempt += 1;
                    log::info!("Could not reach OpenAI; retry {attempt} of {MAX_RETRIES}");
                    tokio::time::sleep(retry_wait(attempt, None)).await;
                    continue;
                }
                Err(e) => return Err(ProviderError::Http(e).to_string()),
            };
            let status = response.status();
            let wait = retry_after(&response);
            let text = response
                .text()
                .await
                .map_err(|e| ProviderError::Http(e).to_string())?;
            let answer: Option<Value> = serde_json::from_str(&text).ok();
            let error = answer
                .as_ref()
                .and_then(|a| a.get("error"))
                .filter(|e| !e.is_null());
            if status.is_success() && error.is_none() {
                return answer
                    .ok_or_else(|| "OpenAI answered with something that is not JSON.".to_string());
            }
            if is_retryable(status.as_u16())
                && attempt < MAX_RETRIES
                && !error.is_some_and(credit_is_used_up)
            {
                attempt += 1;
                log::info!("OpenAI answered HTTP {status}; retry {attempt} of {MAX_RETRIES}");
                tokio::time::sleep(retry_wait(attempt, wait)).await;
                continue;
            }
            return Err(error_message(status.as_u16(), error));
        }
    }

    fn response_format(&self, request: &MetadataGenerationRequest) -> Value {
        let schema = make_schema_strict(&prepare_response_structure(request));
        json!({"type": "json_schema", "json_schema": {"name": "metadata_response", "schema": schema, "strict": true}})
    }

    /// Schema-free chat completion — see [`crate::provider::LlmProvider::generate_text`].
    pub async fn generate_text(
        &self,
        model: Option<&str>,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Option<String> {
        let model = model.unwrap_or(DEFAULT_TEXT_MODEL);
        let mut body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
            ],
        });
        apply_model_tuning(&mut body, model, 0.1, ReasoningEffort::Low, 4096);
        let result = self
            .post_chat(&body)
            .await
            .map_err(|e| log::warn!("OpenAI text request failed: {e}"))
            .ok()?;
        result["choices"][0]["message"]["content"]
            .as_str()
            .map(str::to_string)
    }

    pub async fn generate_metadata(
        &self,
        request: &MetadataGenerationRequest,
    ) -> MetadataGenerationResponse {
        if !self.is_available() {
            return fail(&request.uuid, "OpenAI API not configured".to_string());
        }

        let image_b64 = match image_to_base64(&request.image_data) {
            Ok(b64) => b64,
            Err(e) => return fail(&request.uuid, e.to_string()),
        };
        let data_uri = format!("data:image/jpeg;base64,{image_b64}");
        let system_prompt = prepare_system_prompt(request);
        let user_prompt = prepare_user_prompt(request);
        let response_format = self.response_format(request);
        let max_tokens = request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);

        let mut body = json!({
            "model": request.model,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": data_uri}}]},
            ],
            "response_format": response_format,
        });
        let max_tokens = apply_model_tuning(
            &mut body,
            &request.model,
            request.temperature,
            request.reasoning_effort,
            max_tokens,
        );

        let result = match self.post_chat(&body).await {
            Ok(v) => v,
            Err(e) => return fail(&request.uuid, e),
        };

        let usage = result.get("usage");
        let input_tokens = usage
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let output_tokens = usage
            .and_then(|u| u.get("completion_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;

        // An answer that cannot be used was still paid for.
        let parsed = match read_answer(&result["choices"][0], &request.model, max_tokens) {
            Ok(v) => v,
            Err(e) => {
                return MetadataGenerationResponse {
                    input_tokens,
                    output_tokens,
                    ..fail(&request.uuid, e)
                }
            }
        };

        let keywords = normalize_keywords(
            &parsed.get("keywords").cloned().unwrap_or(json!([])),
            request.keyword_categories.as_ref(),
            KeywordLeafEncoding::for_request(request.bilingual_keywords, request.generate_aliases),
        );
        let caption = if request.generate_caption {
            parsed
                .get("caption")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        };
        let alt_text = alt_text_from(&parsed, request.generate_alt_text);
        let (custom_fields, custom_fields_warning) = read_answers(&request.custom_fields, &parsed);
        let title = if request.generate_title {
            parsed
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        };
        // A requested field the model did not return is a degraded
        // success, not a success: see `missing_field_warning`.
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
            input_tokens,
            output_tokens,
            error: None,
            warning: join_warnings(warning, custom_fields_warning),
        }
    }

    fn edit_response_format(&self, is_raw: Option<bool>) -> Value {
        let schema = make_schema_strict(openai_edit_recipe_schema(is_raw));
        json!({"type": "json_schema", "json_schema": {"name": "lightroom_edit_recipe", "schema": schema, "strict": true}})
    }

    pub async fn generate_edit_recipe(
        &self,
        request: &EditGenerationRequest,
    ) -> EditGenerationResponse {
        if !self.is_available() {
            return fail_edit(&request.uuid, "OpenAI API not configured".to_string());
        }

        let image_b64 = match image_to_base64(&request.image_data) {
            Ok(b64) => b64,
            Err(e) => return fail_edit(&request.uuid, e.to_string()),
        };
        let data_uri = format!("data:image/jpeg;base64,{image_b64}");
        let system_prompt = prepare_edit_system_prompt(request);
        let user_prompt = prepare_edit_user_prompt(request);
        let response_format = self.edit_response_format(request.is_raw);
        let max_tokens = request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);

        let mut body = json!({
            "model": request.model,
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": data_uri}}]},
            ],
            "response_format": response_format,
        });
        let max_tokens = apply_model_tuning(
            &mut body,
            &request.model,
            request.temperature,
            request.reasoning_effort,
            max_tokens,
        );

        let result = match self.post_chat(&body).await {
            Ok(v) => v,
            Err(e) => return fail_edit(&request.uuid, e),
        };

        let usage = result.get("usage");
        let input_tokens = usage
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let output_tokens = usage
            .and_then(|u| u.get("completion_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;

        // An answer that cannot be used was still paid for.
        let parsed = match read_answer(&result["choices"][0], &request.model, max_tokens) {
            Ok(v) => v,
            Err(e) => {
                return EditGenerationResponse {
                    input_tokens,
                    output_tokens,
                    ..fail_edit(&request.uuid, e)
                }
            }
        };

        EditGenerationResponse {
            uuid: request.uuid.clone(),
            success: true,
            recipe: Some(normalize_edit_recipe(&parsed, request.is_raw)),
            input_tokens,
            output_tokens,
            error: None,
            warning: None,
            guardrail_reasons: Vec::new(),
        }
    }

    /// Port of `list_available_models`: fetch `/v1/models`, keep the
    /// models that can describe a photo ([`photo_models`]), cache 1h per api_key.
    pub async fn list_available_models(&self) -> Vec<String> {
        self.list_models_checked().await.unwrap_or_default()
    }

    /// The same, or why the models could not be listed: a key the user entered
    /// that does not work has to say so.
    pub async fn list_models_checked(&self) -> Result<Vec<String>, String> {
        if self.api_key.is_empty() {
            return Ok(Vec::new());
        }
        {
            let cache = model_cache().lock().await;
            if let Some((expires_at, models)) = cache.get(&self.api_key) {
                if Instant::now() < *expires_at {
                    return Ok(models.clone());
                }
            }
        }

        let resp = self
            .client
            .get("https://api.openai.com/v1/models")
            .bearer_auth(&self.api_key)
            // Listing runs inside the plugin's model picker, alongside every
            // other provider: a hanging network must not hold them all up.
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| format!("Could not list OpenAI's models: {e}"))?;
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        let Some(data) = body.get("data").and_then(Value::as_array) else {
            return Err(match status {
                401 | 403 => "OpenAI rejected the API key. Check the key under Plug-in Manager → \
                              Cloud AI and other servers."
                    .to_string(),
                _ => format!(
                    "Could not list OpenAI's models: {}",
                    error_message(status, body.get("error"))
                ),
            });
        };

        let filtered = photo_models(
            data.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str)),
        );

        if !filtered.is_empty() {
            let mut cache = model_cache().lock().await;
            cache.insert(
                self.api_key.clone(),
                (Instant::now() + CACHE_TTL, filtered.clone()),
            );
        }
        Ok(filtered)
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

    #[test]
    fn an_unusable_answer_says_why() {
        let read = |choice: Value| read_answer(&choice, "gpt-6-luna", 2048);
        assert_eq!(
            read(json!({"finish_reason": "stop", "message": {"content": "{\"a\": 1}"}})),
            Ok(json!({"a": 1}))
        );
        let refused = read(json!({
            "finish_reason": "stop",
            "message": {"content": null, "refusal": "I can't help with that."},
        }));
        assert!(refused.unwrap_err().contains("I can't help with that."));
        let cut = read(json!({"finish_reason": "length", "message": {"content": "{"}}));
        assert!(cut.unwrap_err().contains("Max Tokens"));
        assert!(read(json!(null)).is_err());
    }

    #[test]
    fn an_empty_account_is_not_a_rate_limit() {
        assert!(credit_is_used_up(&json!({"code": "insufficient_quota"})));
        assert!(!credit_is_used_up(&json!({"code": "rate_limit_exceeded"})));
    }

    #[test]
    fn model_list_keeps_photo_models_newest_first() {
        let ids = [
            "gpt-4.1",
            "gpt-4.1-mini",
            "gpt-4.1-2025-04-14",
            "gpt-4.1-audio",
            "gpt-4o",
            "gpt-4-turbo",
            "gpt-5",
            "gpt-5-chat",
            "gpt-5.4-mini",
            "gpt-5.4-mini-2026-03-17",
            "gpt-5.6-terra",
            "gpt-6-cyber",
            "gpt-6-luna",
            "gpt-6-luna-healthcare",
            "gpt-6.1-terra",
            "gpt-6.2-cyber",
            "gpt-6.2-sol",
            "gpt-6.3-astra",
            "gpt-image-2.6-flare",
            "gpt-live-1.2",
            "gpt-realtime-2.1",
            "gpt-transcribe",
            "chatgpt-4o-latest",
            "o1-mini",
        ];
        assert_eq!(
            photo_models(ids.into_iter()),
            [
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.1-terra",
                "gpt-6-luna",
                "gpt-5.6-terra",
                "gpt-5.4-mini",
                "gpt-5",
                "gpt-4.1",
                "gpt-4.1-mini",
            ]
        );
    }

    #[test]
    fn versions_decide_which_models_reason() {
        assert_eq!(gpt_version("gpt-6.3-astra"), Some((6, 3)));
        assert_eq!(gpt_version("gpt-6-luna"), Some((6, 0)));
        assert_eq!(gpt_version("gpt-4o"), None);
        for model in ["gpt-5-mini", "gpt-6-luna", "gpt-6.3-astra", "gpt-7", "o3"] {
            assert!(is_reasoning_model(model), "{model}");
        }
        for model in ["gpt-4.1", "gpt-4.1-mini", "gpt-4o"] {
            assert!(!is_reasoning_model(model), "{model}");
        }
        assert!(is_reasoning_model(DEFAULT_TEXT_MODEL));
    }

    #[test]
    fn body_sends_max_completion_tokens_not_the_rejected_max_tokens() {
        // Issue #324: GPT-5 answers `max_tokens` with "Unsupported
        // parameter ... Use 'max_completion_tokens' instead".
        for model in ["gpt-6-luna", "gpt-5-mini", "gpt-4.1", "o3"] {
            let mut body = json!({"model": model});
            let sent = apply_model_tuning(&mut body, model, 0.2, ReasoningEffort::Low, 1234);
            assert_eq!(body["max_completion_tokens"], json!(sent), "{model}");
            assert!(body.get("max_tokens").is_none(), "{model}");
        }
    }

    #[test]
    fn reasoning_models_get_no_temperature_and_the_chosen_effort() {
        for model in ["gpt-5.6-luna", "gpt-6-luna", "gpt-6.3-astra"] {
            for effort in [
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ] {
                let mut body = json!({});
                let sent = apply_model_tuning(&mut body, model, 0.2, effort, 2048);
                assert!(body.get("temperature").is_none(), "{model}");
                assert_eq!(body["reasoning_effort"], json!(effort.as_str()));
                // The reasoning comes out of the same budget as the answer.
                assert_eq!(sent, 2048 + effort.thinking_headroom());
                assert_eq!(body["max_completion_tokens"], json!(sent));
            }
        }

        // A model that does not reason keeps the user's temperature and
        // limit, whatever the Analysis depth says.
        let mut body = json!({});
        let sent = apply_model_tuning(&mut body, "gpt-4.1-mini", 0.2, ReasoningEffort::High, 2048);
        assert_eq!(body["temperature"], json!(0.2));
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(sent, 2048);
        assert_eq!(body["max_completion_tokens"], json!(2048));
    }

    #[test]
    fn length_error_names_the_parameter_actually_sent() {
        let msg = length_error("gpt-4.1", 2048);
        assert!(msg.contains("max_completion_tokens=2048"), "{msg}");
        assert!(!msg.contains("reasoning"), "{msg}");
        // Reasoning models burn part of the same budget invisibly, so the
        // advice to raise the limit needs that context.
        assert!(length_error("gpt-5-mini", 2048).contains("internal reasoning"));
    }
}
