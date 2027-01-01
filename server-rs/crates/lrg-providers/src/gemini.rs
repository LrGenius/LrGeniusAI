//! Port of `providers/gemini.py`. The Python code goes through the
//! `google-genai` SDK; this talks to the same public Generative Language
//! REST API (`v1beta/models/{model}:generateContent`, `v1beta/models`)
//! directly via `reqwest`. Not live-tested against a real API key in this
//! environment (none was reachable) — request/response shapes follow the
//! documented REST contract and the SDK's own field mapping.

use std::cmp::Reverse;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::custom_fields::read_answers;
use crate::edit_recipe::{gemini_edit_recipe_schema, normalize_edit_recipe};
use crate::gemini_schema::prepare_gemini_response_schema;
use crate::image_encode::image_to_base64;
use crate::keyword_taxonomy::KeywordLeafEncoding;
use crate::normalize::{alt_text_from, join_warnings, missing_field_warning, normalize_keywords};
use crate::prompts::{
    prepare_edit_system_prompt, prepare_edit_user_prompt, prepare_system_prompt,
    prepare_user_prompt,
};
use crate::retry::{is_retryable, retry_after, retry_wait, MAX_RETRIES};
use crate::types::{
    EditGenerationRequest, EditGenerationResponse, MetadataGenerationRequest,
    MetadataGenerationResponse, ProviderError, ReasoningEffort,
};

const DEFAULT_MAX_TOKENS: u32 = 2048;
const API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Gemini accepts the API key either as a `?key=` query parameter or in this
/// header. The header is the one to use: a URL travels into places a header
/// does not — `reqwest`'s error messages (which this module hands to the
/// plugin, and the plugin shows the user), proxy and server access logs, and
/// anything that later prints the request. Same wire, one fewer place for the
/// key to end up in clear text.
const API_KEY_HEADER: &str = "x-goog-api-key";

const ALLOWED_PREFIX: &str = "gemini-";
const BLOCKED_PREFIXES: [&str; 1] = ["gemini-1.0"];
const BLOCKED_SUBSTRINGS: [&str; 17] = [
    "tuning",
    "embedding",
    "aqa",
    "imagen",
    "bison",
    "tts",
    "image",
    "computer",
    "customtools",
    "robotics",
    "latest",
    // Speech, live, video and decision models: none answers with text on a
    // photo.
    "audio",
    "live",
    "transcribe",
    "omni",
    "banana",
    "decision",
];

/// The model for text requests that name none: Google's cheapest current one.
const DEFAULT_TEXT_MODEL: &str = "gemini-3.5-flash-lite";

/// What an id without a version number counts as. Google names some current
/// models without one (`gemini-helium`, a Gemini 4 model).
const UNVERSIONED: (u32, u32) = (4, 0);
const CACHE_TTL: Duration = Duration::from_secs(3600);

fn snapshot_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-\d{3}$").unwrap())
}

/// `(major, minor)` of a Gemini id: `gemini-3.8-flash` is `(3, 8)`,
/// `gemini-4-neon` `(4, 0)`, and [`UNVERSIONED`] for `gemini-helium`.
fn gemini_version(model: &str) -> (u32, u32) {
    let version = model
        .strip_prefix(ALLOWED_PREFIX)
        .and_then(|rest| rest.split('-').next())
        .unwrap_or_default();
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    match (major.parse(), minor.parse()) {
        (Ok(major), Ok(minor)) => (major, minor),
        _ => UNVERSIONED,
    }
}

/// Newest version first, a preview after the finished models of its version.
fn sort_newest_first(models: &mut [String]) {
    models.sort_by_cached_key(|id| {
        (
            Reverse(gemini_version(id)),
            id.contains("preview"),
            id.clone(),
        )
    });
}

/// Gemini 3 and later take a `thinkingLevel` instead of a budget, and no
/// temperature: 3.6 Flash and newer ignore one, and Google announces that
/// future models may refuse it. Read from the version, so that the next
/// generation is not left thinking at its (high) default.
fn takes_thinking_level(model_name: &str) -> bool {
    gemini_version(model_name).0 >= 3
}

/// Thinking config for models that support/require it, REST-shaped
/// (`thinkingBudget` or `thinkingLevel`), or `None` for everything else.
///
/// It follows the plug-in's Analysis depth. At `Low` — the default — a
/// model from Gemini 3 on gets `thinkingLevel: low` and a 2.5 model the
/// smallest budget it takes: the API default thinks harder (`high` on most
/// Gemini 4 models), and thought tokens are billed as output, while a plain
/// description has little to gain from them. `low`, `medium` and `high` are
/// the levels all Gemini 4 models take; most refuse `minimal`. `High` lets a
/// 2.5 model decide for itself (`-1`, dynamic).
fn thinking_config(model_name: &str, effort: ReasoningEffort) -> Option<Value> {
    let budget = |low: i64| match effort {
        ReasoningEffort::Low => low,
        ReasoningEffort::Medium => 2048,
        ReasoningEffort::High => -1,
    };
    match model_name {
        // 2.5 Pro cannot stop thinking; 128 is the smallest budget it takes.
        "gemini-2.5-pro" => Some(json!({"thinkingBudget": budget(128)})),
        "gemini-2.5-flash" | "gemini-2.5-flash-lite" => Some(json!({"thinkingBudget": budget(0)})),
        m if takes_thinking_level(m) => Some(json!({"thinkingLevel": effort.as_str()})),
        _ => None,
    }
}

/// Whether a thinking config lets the model think at all.
fn thinks(thinking: Option<&Value>) -> bool {
    thinking.is_some_and(|tc| tc.get("thinkingBudget") != Some(&json!(0)))
}

/// Gemini 3 models that predate the `medium` thinking level reject it with a
/// 400 (`gemini-3-pro-preview` knew only `low` and `high`).
fn rejects_medium_thinking_level(generation_config: &Value, error: &str) -> bool {
    generation_config
        .pointer("/thinkingConfig/thinkingLevel")
        .and_then(Value::as_str)
        == Some("medium")
        && error.to_ascii_lowercase().contains("thinking")
}

/// The entries of an error's `details` that carry `field`.
fn error_details<'a>(error: &'a Value, field: &'a str) -> impl Iterator<Item = &'a Value> {
    error
        .get("details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(move |detail| detail.get(field))
}

/// The wait Gemini asks for in the error body (`RetryInfo.retryDelay`, such
/// as `"37s"` or `"1.5s"`), in whole seconds, rounded up.
fn retry_delay(error: &Value) -> Option<u64> {
    let secs: f64 = error_details(error, "retryDelay")
        .find_map(Value::as_str)?
        .strip_suffix('s')?
        .parse()
        .ok()?;
    Some(secs.ceil() as u64)
}

/// Whether a daily quota ran out (`QuotaFailure`): waiting seconds does not
/// bring it back, and would only slow down every remaining photo of the run.
fn daily_quota_is_used_up(error: &Value) -> bool {
    error_details(error, "violations")
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|violation| violation.get("quotaId").and_then(Value::as_str))
        .any(|id| id.contains("PerDay"))
}

/// Port of `_clean_gemini_response`: strips markdown code-fence artifacts
/// Gemini sometimes wraps structured output in.
fn clean_gemini_response(text: &str) -> String {
    let mut t = text;
    if let Some(rest) = t.strip_prefix("```json") {
        t = rest;
    } else if let Some(rest) = t.strip_prefix("```") {
        t = rest;
    }
    if let Some(rest) = t.strip_suffix("```") {
        t = rest;
    }
    t.trim().to_string()
}

type ModelCache = std::collections::HashMap<String, (Instant, Vec<String>)>;
static MODEL_CACHE: OnceLock<Mutex<ModelCache>> = OnceLock::new();
fn model_cache() -> &'static Mutex<ModelCache> {
    MODEL_CACHE.get_or_init(|| Mutex::new(ModelCache::new()))
}

pub struct GeminiProvider {
    client: reqwest::Client,
    api_key: String,
}

impl GeminiProvider {
    pub fn new(api_key: String) -> Self {
        GeminiProvider {
            client: reqwest::Client::new(),
            api_key,
        }
    }

    pub fn is_available(&self) -> bool {
        !self.api_key.is_empty()
    }

    /// The `generationConfig` for one photo, and the token limit it sets.
    ///
    /// A model that thinks gets room for it on top of the user's Max Tokens:
    /// thought tokens count against `maxOutputTokens`. From Gemini 3 on there
    /// is no `temperature` — see [`takes_thinking_level`]; on Gemini 3 lower
    /// values than the default also make it loop.
    fn generation_config(
        &self,
        response_schema: Value,
        temperature: f64,
        effort: ReasoningEffort,
        max_output_tokens: u32,
        model_name: &str,
    ) -> (Value, u32) {
        let thinking = thinking_config(model_name, effort);
        let limit = if thinks(thinking.as_ref()) {
            max_output_tokens.saturating_add(effort.thinking_headroom())
        } else {
            max_output_tokens
        };
        let mut config = json!({
            "responseMimeType": "application/json",
            "responseSchema": response_schema,
            "maxOutputTokens": limit,
        });
        if !takes_thinking_level(model_name) {
            config["temperature"] = json!(temperature);
        }
        if let Some(tc) = thinking {
            config["thinkingConfig"] = tc;
        }
        (config, limit)
    }

    /// [`Self::call_generate_content`], once more at `thinkingLevel: high`
    /// when the model turns down `medium` — see
    /// [`rejects_medium_thinking_level`]. The warning says it happened, since
    /// the photo was then analyzed at a higher, costlier level than asked.
    async fn generate_with_thinking_fallback(
        &self,
        model_name: &str,
        system_instruction: &str,
        user_prompt: &str,
        image_data: &[u8],
        mut generation_config: Value,
    ) -> Result<(Value, Option<String>), String> {
        match self
            .call_generate_content(
                model_name,
                system_instruction,
                user_prompt,
                image_data,
                generation_config.clone(),
            )
            .await
        {
            Ok(result) => Ok((result, None)),
            Err(e) if rejects_medium_thinking_level(&generation_config, &e) => {
                generation_config["thinkingConfig"]["thinkingLevel"] = json!("high");
                let result = self
                    .call_generate_content(
                        model_name,
                        system_instruction,
                        user_prompt,
                        image_data,
                        generation_config,
                    )
                    .await?;
                Ok((
                    result,
                    Some(format!(
                        "{model_name} does not offer the Balanced analysis depth, so the photo was analyzed at Thorough instead. Choose Fast or Thorough in the Tag & Describe dialog for this model."
                    )),
                ))
            }
            Err(e) => Err(e),
        }
    }

    async fn call_generate_content(
        &self,
        model_name: &str,
        system_instruction: &str,
        user_prompt: &str,
        image_data: &[u8],
        generation_config: Value,
    ) -> Result<Value, String> {
        let image_b64 = image_to_base64(image_data).map_err(|e| e.to_string())?;
        let url = format!("{API_BASE}/models/{model_name}:generateContent");
        let body = json!({
            "systemInstruction": {"parts": [{"text": system_instruction}]},
            "contents": [{
                "role": "user",
                "parts": [
                    {"text": user_prompt},
                    {"inlineData": {"mimeType": "image/jpeg", "data": image_b64}},
                ],
            }],
            "generationConfig": generation_config,
        });

        self.post_json(&url, &body, Duration::from_secs(300)).await
    }

    /// POST a generation request and read the JSON answer. A busy or
    /// rate-limited API and a failed connection are retried up to
    /// [`MAX_RETRIES`] times; an exhausted daily quota is not.
    async fn post_json(&self, url: &str, body: &Value, timeout: Duration) -> Result<Value, String> {
        let mut attempt = 0;
        loop {
            let response = match self
                .client
                .post(url)
                .header(API_KEY_HEADER, &self.api_key)
                .json(body)
                .timeout(timeout)
                .send()
                .await
            {
                Ok(response) => response,
                Err(e) if e.is_connect() && attempt < MAX_RETRIES => {
                    attempt += 1;
                    log::info!("Could not reach Gemini; retry {attempt} of {MAX_RETRIES}");
                    tokio::time::sleep(retry_wait(attempt, None)).await;
                    continue;
                }
                Err(e) => return Err(ProviderError::Http(e).to_string()),
            };
            let status = response.status();
            let header_wait = retry_after(&response);
            let text = response
                .text()
                .await
                .map_err(|e| ProviderError::Http(e).to_string())?;
            let answer: Option<Value> = serde_json::from_str(&text).ok();
            let error = answer.as_ref().and_then(|a| a.get("error"));
            if status.is_success() && error.is_none() {
                return answer
                    .ok_or_else(|| "Gemini answered with something that is not JSON.".to_string());
            }
            if is_retryable(status.as_u16())
                && attempt < MAX_RETRIES
                && !error.is_some_and(daily_quota_is_used_up)
            {
                attempt += 1;
                log::info!("Gemini answered HTTP {status}; retry {attempt} of {MAX_RETRIES}");
                let wait = header_wait.or_else(|| error.and_then(retry_delay));
                tokio::time::sleep(retry_wait(attempt, wait)).await;
                continue;
            }
            return Err(error
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("Gemini answered HTTP {status}. Try again in a few minutes.")
                }));
        }
    }

    /// Schema-free chat completion — see [`crate::provider::LlmProvider::generate_text`].
    pub async fn generate_text(
        &self,
        model: Option<&str>,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Option<String> {
        let model = model.unwrap_or(DEFAULT_TEXT_MODEL);
        let url = format!("{API_BASE}/models/{model}:generateContent");
        let effort = ReasoningEffort::Low;
        let mut generation_config = json!({"maxOutputTokens": 4096 + effort.thinking_headroom()});
        if !takes_thinking_level(model) {
            generation_config["temperature"] = json!(0.1);
        }
        if let Some(thinking) = thinking_config(model, effort) {
            generation_config["thinkingConfig"] = thinking;
        }
        let body = json!({
            "systemInstruction": {"parts": [{"text": system_prompt}]},
            "contents": [{"role": "user", "parts": [{"text": user_prompt}]}],
            "generationConfig": generation_config,
        });
        let result = self
            .post_json(&url, &body, Duration::from_secs(120))
            .await
            .map_err(|e| log::warn!("Gemini text request failed: {e}"))
            .ok()?;
        let parts = result["candidates"][0]["content"]["parts"].as_array()?;
        let text: String = parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then_some(text)
    }

    pub async fn generate_metadata(
        &self,
        request: &MetadataGenerationRequest,
    ) -> MetadataGenerationResponse {
        let api_key = if let Some(k) = &request.api_key {
            k.clone()
        } else {
            self.api_key.clone()
        };
        if api_key.is_empty() {
            return fail(&request.uuid, "Gemini API not configured".to_string());
        }
        let effective = GeminiProvider::new(api_key);

        let system_instruction = prepare_system_prompt(request);
        let user_prompt = prepare_user_prompt(request);
        let response_schema = prepare_gemini_response_schema(request);
        let (generation_config, max_tokens) = effective.generation_config(
            response_schema,
            request.temperature,
            request.reasoning_effort,
            request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            &request.model,
        );

        let (result, fallback_warning) = match effective
            .generate_with_thinking_fallback(
                &request.model,
                &system_instruction,
                &user_prompt,
                &request.image_data,
                generation_config,
            )
            .await
        {
            Ok(r) => r,
            Err(e) => return fail(&request.uuid, e),
        };

        let (input_tokens, output_tokens) = usage_tokens(&result);

        if let Some(block_reason) = result
            .get("promptFeedback")
            .and_then(|pf| pf.get("blockReason"))
            .and_then(Value::as_str)
        {
            return MetadataGenerationResponse {
                uuid: request.uuid.clone(),
                success: false,
                error: Some(format!("Gemini blocked request: {block_reason}")),
                input_tokens,
                output_tokens,
                ..Default::default()
            };
        }

        let candidate = &result["candidates"][0];
        let finish_reason = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .unwrap_or("");
        // The request was answered and billed from here on, so every failure
        // below carries the token counts — otherwise the run's token summary
        // reports `out=0` for exactly the photos that cost the most.
        let fail_billed = |error: String| MetadataGenerationResponse {
            input_tokens,
            output_tokens,
            ..fail(&request.uuid, error)
        };
        if finish_reason.contains("MAX_TOKENS") {
            return fail_billed(max_tokens_message(max_tokens, output_tokens, Some(
                "If you use hierarchical keywords, a large taxonomy increases token usage significantly.",
            )));
        }

        let text = extract_text(candidate);
        let Some(text) = text else {
            return fail_billed("Gemini returned no usable text in response".to_string());
        };
        let cleaned = clean_gemini_response(&text);
        let parsed: Value = match serde_json::from_str(&cleaned) {
            Ok(v) => v,
            Err(e) => return fail_billed(format!("JSON parsing error: {e}")),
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
        let warning = join_warnings(
            fallback_warning,
            missing_field_warning(
                request,
                Some(&keywords),
                caption.as_ref(),
                title.as_ref(),
                alt_text.as_ref(),
            ),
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

    pub async fn generate_edit_recipe(
        &self,
        request: &EditGenerationRequest,
    ) -> EditGenerationResponse {
        let api_key = if let Some(k) = &request.api_key {
            k.clone()
        } else {
            self.api_key.clone()
        };
        if api_key.is_empty() {
            return fail_edit(&request.uuid, "Gemini API not configured".to_string());
        }
        let effective = GeminiProvider::new(api_key);

        let system_instruction = prepare_edit_system_prompt(request);
        let user_prompt = prepare_edit_user_prompt(request);
        let (generation_config, max_tokens) = effective.generation_config(
            gemini_edit_recipe_schema(request.is_raw).clone(),
            request.temperature,
            request.reasoning_effort,
            request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            &request.model,
        );

        let (result, fallback_warning) = match effective
            .generate_with_thinking_fallback(
                &request.model,
                &system_instruction,
                &user_prompt,
                &request.image_data,
                generation_config,
            )
            .await
        {
            Ok(r) => r,
            Err(e) => return fail_edit(&request.uuid, e),
        };

        let (input_tokens, output_tokens) = usage_tokens(&result);

        let candidate = &result["candidates"][0];
        let finish_reason = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .unwrap_or("");
        // Billed from here on — see `generate_metadata`.
        let fail_edit_billed = |error: String| EditGenerationResponse {
            input_tokens,
            output_tokens,
            ..fail_edit(&request.uuid, error)
        };
        if finish_reason.contains("MAX_TOKENS") {
            return fail_edit_billed(max_tokens_message(max_tokens, output_tokens, None));
        }

        let text = extract_text(candidate);
        let Some(text) = text else {
            return fail_edit_billed("Gemini returned no usable text in response".to_string());
        };
        let cleaned = clean_gemini_response(&text);
        let parsed: Value = match serde_json::from_str(&cleaned) {
            Ok(v) => v,
            Err(e) => return fail_edit_billed(format!("JSON parsing error: {e}")),
        };

        EditGenerationResponse {
            uuid: request.uuid.clone(),
            success: true,
            recipe: Some(normalize_edit_recipe(&parsed, request.is_raw)),
            input_tokens,
            output_tokens,
            error: None,
            warning: fallback_warning,
            guardrail_reasons: Vec::new(),
        }
    }

    /// Port of `list_available_models`: paginate `v1beta/models`, keep
    /// `generateContent`-capable `gemini-*` ids, apply block lists,
    /// collapse `<stem>`/`<stem>-latest` to the shorter id, cache 1h.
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

        let mut raw_models: Vec<Value> = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..20 {
            let mut url = format!("{API_BASE}/models?pageSize=200");
            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={token}"));
            }
            let resp = self
                .client
                .get(&url)
                .header(API_KEY_HEADER, &self.api_key)
                // See OpenAiProvider::list_available_models.
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await
                .map_err(|e| format!("Could not list Gemini's models: {e}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if !status.is_success() || body.is_null() {
                let detail = body
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("no details");
                // Google answers a wrong key with a 400, not a 401.
                let bad_key = matches!(status.as_u16(), 401 | 403)
                    || detail.to_ascii_lowercase().contains("api key");
                return Err(if bad_key {
                    format!(
                        "Gemini rejected the API key ({detail}). Check the key under Plug-in \
                         Manager → Cloud AI and other servers."
                    )
                } else {
                    format!("Could not list Gemini's models: HTTP {status} ({detail})")
                });
            }
            if let Some(models) = body.get("models").and_then(Value::as_array) {
                raw_models.extend(models.iter().cloned());
            }
            page_token = body
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_string);
            if page_token.is_none() {
                break;
            }
        }

        let mut candidates: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for model in &raw_models {
            let methods = model
                .get("supportedGenerationMethods")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                .unwrap_or_default();
            if !methods.contains(&"generateContent") {
                continue;
            }
            let full_name = model.get("name").and_then(Value::as_str).unwrap_or("");
            let model_id = full_name.strip_prefix("models/").unwrap_or(full_name);

            if !model_id.starts_with(ALLOWED_PREFIX) {
                continue;
            }
            if BLOCKED_PREFIXES.iter().any(|p| model_id.starts_with(p)) {
                continue;
            }
            if BLOCKED_SUBSTRINGS.iter().any(|s| model_id.contains(s)) {
                continue;
            }
            if snapshot_re().is_match(model_id) {
                continue;
            }

            let stem = model_id.strip_suffix("-latest").unwrap_or(model_id);
            match candidates.get(stem) {
                Some(existing) if existing.len() <= model_id.len() => {}
                _ => {
                    candidates.insert(stem.to_string(), model_id.to_string());
                }
            }
        }

        let mut filtered: Vec<String> = candidates.into_values().collect();
        sort_newest_first(&mut filtered);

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

fn extract_text(candidate: &Value) -> Option<String> {
    let parts = candidate.get("content")?.get("parts")?.as_array()?;
    let collected: Vec<&str> = parts
        .iter()
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect();
    if collected.is_empty() {
        None
    } else {
        Some(collected.join("\n"))
    }
}

/// `(input, output)` token counts. Output includes `thoughtsTokenCount`:
/// Gemini reports thinking separately from `candidatesTokenCount`, but bills
/// it as output and counts it against `maxOutputTokens`, so leaving it out
/// understates both the cost and how close a photo came to the limit.
fn usage_tokens(result: &Value) -> (u32, u32) {
    let usage = result.get("usageMetadata");
    let count = |key: &str| {
        usage
            .and_then(|u| u.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
    };
    (
        count("promptTokenCount"),
        count("candidatesTokenCount").saturating_add(count("thoughtsTokenCount")),
    )
}

/// The error for a response cut off at `maxOutputTokens`. Raising the limit
/// is the fix only when the answer is genuinely long; a model that loops
/// (repeating phrases until it is cut off) hits any limit, and a user told
/// only to "raise Max Tokens" keeps raising it for nothing (issue #368).
fn max_tokens_message(max_tokens: u32, output_tokens: u32, hint: Option<&str>) -> String {
    let mut msg = format!(
        "Gemini stopped before finishing the response because the token limit was reached \
         (max_output_tokens={max_tokens}, {output_tokens} output tokens used). \
         Raise the Max Tokens setting in the plugin (General tab → AI Model section) — try 4096 or higher."
    );
    if let Some(hint) = hint {
        msg.push(' ');
        msg.push_str(hint);
    }
    msg.push_str(
        " If the same photo still fails at a higher limit, the model is repeating itself \
         rather than running short of room: switch to a different Gemini model.",
    );
    msg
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
    use axum::http::StatusCode;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Posts to a server that gives `replies` in order (the last one again
    /// and again); returns the result and how often it was asked.
    async fn post_to(replies: Vec<(u16, String)>) -> (Result<Value, String>, usize) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let app = axum::Router::new().fallback(move || {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            let (status, body) = replies[call.min(replies.len() - 1)].clone();
            async move { (StatusCode::from_u16(status).unwrap(), body) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = GeminiProvider::new("key".into())
            .post_json(&url, &json!({}), Duration::from_secs(5))
            .await;
        (result, calls.load(Ordering::SeqCst))
    }

    /// An error body asking for no wait, so the tests do not sleep.
    fn error_body(message: &str, quota_id: &str) -> String {
        json!({"error": {"message": message, "details": [
            {"violations": [{"quotaId": quota_id}]},
            {"retryDelay": "0s"},
        ]}})
        .to_string()
    }

    #[tokio::test]
    async fn high_demand_is_retried_until_it_answers() {
        let busy = (503, error_body("high demand", ""));
        let (result, calls) = post_to(vec![busy.clone(), busy, (200, r#"{"ok":1}"#.into())]).await;
        assert_eq!(result, Ok(json!({"ok": 1})));
        assert_eq!(calls, 3);
    }

    #[tokio::test]
    async fn lasting_high_demand_reports_geminis_own_message() {
        let (result, calls) = post_to(vec![(503, error_body("high demand", ""))]).await;
        assert_eq!(result, Err("high demand".to_string()));
        assert_eq!(calls, 1 + MAX_RETRIES as usize);
    }

    #[tokio::test]
    async fn a_bad_request_or_a_used_up_daily_quota_is_not_retried() {
        let (result, calls) = post_to(vec![(400, error_body("bad key", ""))]).await;
        assert_eq!((result, calls), (Err("bad key".to_string()), 1));

        let per_day = "GenerateRequestsPerDayPerProjectPerModel-FreeTier";
        let (result, calls) = post_to(vec![(429, error_body("quota", per_day))]).await;
        assert_eq!((result, calls), (Err("quota".to_string()), 1));

        let per_minute = "GenerateRequestsPerMinutePerProjectPerModel-FreeTier";
        let (_, calls) = post_to(vec![(429, error_body("quota", per_minute))]).await;
        assert_eq!(calls, 1 + MAX_RETRIES as usize);
    }

    #[test]
    fn the_retry_delay_is_read_in_whole_seconds() {
        let error = |delay: &str| json!({"details": [{"retryDelay": delay}]});
        assert_eq!(retry_delay(&error("37s")), Some(37));
        assert_eq!(retry_delay(&error("1.5s")), Some(2));
        assert_eq!(retry_delay(&error("soon")), None);
        assert_eq!(retry_delay(&json!({})), None);
    }

    #[test]
    fn clean_response_strips_json_code_fence() {
        assert_eq!(
            clean_gemini_response("```json\n{\"a\":1}\n```"),
            "{\"a\":1}"
        );
        assert_eq!(clean_gemini_response("```\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(clean_gemini_response("  {\"a\":1}  "), "{\"a\":1}");
    }

    #[test]
    fn models_are_listed_newest_first_and_previews_after_their_version() {
        let mut models: Vec<String> = [
            "gemini-2.0-flash",
            "gemini-2.5-pro",
            "gemini-2.5-pro-preview",
            "gemini-3-flash-preview",
            "gemini-3.5-flash-lite",
            "gemini-3.8-flash",
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-helium",
        ]
        .map(String::from)
        .to_vec();
        sort_newest_first(&mut models);
        assert_eq!(
            models,
            [
                "gemini-4-carbon",
                "gemini-4-neon",
                "gemini-helium",
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite",
                "gemini-3-flash-preview",
                "gemini-2.5-pro",
                "gemini-2.5-pro-preview",
                "gemini-2.0-flash",
            ]
        );
    }

    #[test]
    fn thinking_config_matches_model_specific_shape() {
        use ReasoningEffort::{High, Low, Medium};
        // Low is what every request asked for before Analysis depth existed.
        assert_eq!(
            thinking_config("gemini-2.5-pro", Low),
            Some(json!({"thinkingBudget": 128}))
        );
        assert_eq!(
            thinking_config("gemini-2.5-flash", Low),
            Some(json!({"thinkingBudget": 0}))
        );
        assert_eq!(
            thinking_config("gemini-2.5-flash-lite", Medium),
            Some(json!({"thinkingBudget": 2048}))
        );
        assert_eq!(
            thinking_config("gemini-2.5-pro", High),
            Some(json!({"thinkingBudget": -1}))
        );
        for leveled in [
            "gemini-3-pro-preview",
            "gemini-3.8-flash",
            "gemini-4-carbon",
            "gemini-4-hydrogen",
            "gemini-4-neon",
            "gemini-helium",
            "gemini-5-next",
            DEFAULT_TEXT_MODEL,
        ] {
            for effort in [Low, Medium, High] {
                assert_eq!(
                    thinking_config(leveled, effort),
                    Some(json!({"thinkingLevel": effort.as_str()})),
                    "{leveled}"
                );
            }
        }
        assert_eq!(thinking_config("gemini-2.0-flash", High), None);
    }

    #[test]
    fn gemini_3_and_4_get_no_temperature_and_thinking_gets_headroom() {
        let provider = GeminiProvider::new(String::new());
        for model in ["gemini-3.1-pro-preview", "gemini-4-neon", "gemini-helium"] {
            let (config, limit) =
                provider.generation_config(json!({}), 0.1, ReasoningEffort::Medium, 2048, model);
            assert!(config.get("temperature").is_none(), "{config}");
            assert_eq!(limit, 2048 + ReasoningEffort::Medium.thinking_headroom());
            assert_eq!(config["maxOutputTokens"], json!(limit));
            assert_eq!(config["thinkingConfig"], json!({"thinkingLevel": "medium"}));
        }

        // 2.5 keeps the user's temperature; with a zero budget it does not
        // think, so it needs no room for it.
        let (config, limit) = provider.generation_config(
            json!({}),
            0.1,
            ReasoningEffort::Low,
            2048,
            "gemini-2.5-flash",
        );
        assert_eq!(config["temperature"], json!(0.1));
        assert_eq!(limit, 2048);

        let (config, limit) = provider.generation_config(
            json!({}),
            0.3,
            ReasoningEffort::High,
            2048,
            "gemini-2.0-flash",
        );
        assert_eq!(config["temperature"], json!(0.3));
        assert!(config.get("thinkingConfig").is_none());
        assert_eq!(limit, 2048);
    }

    #[test]
    fn only_a_rejected_medium_level_is_retried() {
        let medium = json!({"thinkingConfig": {"thinkingLevel": "medium"}});
        let low = json!({"thinkingConfig": {"thinkingLevel": "low"}});
        let error = "Thinking level MEDIUM is not supported for this model.";
        assert!(rejects_medium_thinking_level(&medium, error));
        assert!(!rejects_medium_thinking_level(&low, error));
        assert!(!rejects_medium_thinking_level(
            &medium,
            "API key not valid."
        ));
    }

    #[test]
    fn extract_text_joins_multiple_parts() {
        let candidate = json!({"content": {"parts": [{"text": "a"}, {"text": "b"}]}});
        assert_eq!(extract_text(&candidate), Some("a\nb".to_string()));
        assert_eq!(extract_text(&json!({})), None);
    }

    #[test]
    fn usage_tokens_reads_prompt_and_candidate_counts() {
        let result = json!({"usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 34}});
        assert_eq!(usage_tokens(&result), (12, 34));
        assert_eq!(usage_tokens(&json!({})), (0, 0));
    }

    #[test]
    fn usage_tokens_counts_thinking_as_output() {
        let result = json!({"usageMetadata": {
            "promptTokenCount": 3834, "candidatesTokenCount": 7175, "thoughtsTokenCount": 1002
        }});
        assert_eq!(usage_tokens(&result), (3834, 8177));
    }

    #[test]
    fn max_tokens_message_names_the_limit_usage_and_the_looping_case() {
        let msg = max_tokens_message(8192, 8177, Some("Taxonomy hint."));
        assert!(msg.contains("max_output_tokens=8192"));
        assert!(msg.contains("8177 output tokens used"));
        assert!(msg.contains("Taxonomy hint."));
        assert!(msg.contains("repeating itself"));
        assert!(!max_tokens_message(2048, 2048, None).contains("  "));
    }
}
