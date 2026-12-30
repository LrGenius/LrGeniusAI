//! OpenAI and Gemini against their real, paid APIs: the model list, one
//! analyzed photo, one tool call answered with a photo, one text request.
//! Costs a few cents. Each test needs its key in the environment:
//!
//! ```bash
//! OPENAI_API_KEY=… GEMINI_API_KEY=… \
//!   cargo test -p lrg-providers --test live_cloud -- --ignored --nocapture
//! ```

use std::sync::Arc;

use serde_json::json;

use lrg_providers::chat::{
    ChatImage, ChatMessage, ChatModel, ChatPart, ChatRequest, ChatRole, ToolResult, ToolSpec,
};
use lrg_providers::cloud_chat::build_chat_model;
use lrg_providers::gemini::GeminiProvider;
use lrg_providers::openai::OpenAiProvider;
use lrg_providers::provider::ProviderSelection;
use lrg_providers::types::{MetadataGenerationRequest, MetadataGenerationResponse};

const PHOTO: &[u8] = include_bytes!("../../../testdata/astronaut.jpg");

fn key(variable: &str) -> String {
    std::env::var(variable)
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| panic!("set {variable} to run this test"))
}

fn analysis(model: &str) -> MetadataGenerationRequest {
    MetadataGenerationRequest {
        uuid: "live".into(),
        image_data: PHOTO.to_vec(),
        model: model.into(),
        language: "English".into(),
        generate_keywords: true,
        generate_caption: true,
        generate_title: true,
        temperature: 0.1,
        ..Default::default()
    }
}

fn check_analysis(model: &str, response: MetadataGenerationResponse) {
    println!(
        "{model} photo: title={:?} caption={:?} keywords={:?} warning={:?} in={} out={}",
        response.title,
        response.caption,
        response.keywords,
        response.warning,
        response.input_tokens,
        response.output_tokens
    );
    assert!(response.success, "{model}: {:?}", response.error);
    assert!(response.title.is_some_and(|t| !t.is_empty()), "{model}");
    assert!(response.caption.is_some_and(|c| !c.is_empty()), "{model}");
    assert_eq!(response.warning, None, "{model}");
}

/// Asks for a photo through a tool, hands it over, and wants an answer that
/// could only come from looking at it.
async fn check_tool_chat(provider: &str, key: &str, model: &str) {
    let selection = ProviderSelection {
        name: provider.into(),
        api_key: Some(key.into()),
        ..Default::default()
    };
    let chat: Arc<dyn ChatModel> = build_chat_model(&selection, model).unwrap();
    let mut request = ChatRequest {
        system: "You work in a photo catalog. Look at a photo with view_photo before you \
                 describe it."
            .into(),
        messages: vec![ChatMessage::user_text(
            "What is the person in photo p1 wearing? Answer in one sentence.",
        )],
        tools: vec![ToolSpec {
            name: "view_photo".into(),
            description: "Shows a photo.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "photo_id": {"type": "string"},
                    "note": {"type": ["string", "null"], "description": "Optional."}
                },
                "required": ["photo_id"]
            }),
        }],
        max_tokens: 1536,
        temperature: 0.0,
    };
    let turn = chat
        .complete(&request, None)
        .await
        .unwrap_or_else(|e| panic!("{model}, first turn: {e}"));
    println!("{model} chat: calls={:?}", turn.tool_calls);
    assert!(!turn.tool_calls.is_empty(), "{model} called no tool");
    assert_eq!(turn.tool_calls[0].arguments["photo_id"], "p1", "{model}");
    request.messages.push(turn.to_message());
    request.messages.push(ChatMessage {
        role: ChatRole::User,
        parts: turn
            .tool_calls
            .iter()
            .map(|call| {
                ChatPart::ToolResult(ToolResult {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    text: "{\"photo_id\":\"p1\"}".into(),
                    images: vec![ChatImage {
                        data: PHOTO.to_vec(),
                        mime_type: "image/jpeg".into(),
                    }],
                    is_error: false,
                })
            })
            .collect(),
    });
    let turn = chat
        .complete(&request, None)
        .await
        .unwrap_or_else(|e| panic!("{model}, second turn: {e}"));
    println!("{model} chat: {}", turn.text);
    assert!(turn.text.to_lowercase().contains("suit"), "{}", turn.text);
}

#[tokio::test]
#[ignore = "paid API; needs OPENAI_API_KEY"]
async fn openai_gpt_6() {
    let key = key("OPENAI_API_KEY");
    let model = "gpt-6-luna";
    let provider = OpenAiProvider::new(key.clone());
    let models = provider.list_available_models().await;
    println!("OpenAI models: {models:?}");
    assert!(models.iter().any(|m| m == model), "{models:?}");
    check_analysis(model, provider.generate_metadata(&analysis(model)).await);
    check_tool_chat("chatgpt", &key, model).await;
    let text = provider
        .generate_text(None, "Be brief.", "Say hello.")
        .await;
    assert!(text.is_some(), "the fallback model gave no text");
}

#[tokio::test]
#[ignore = "paid API; needs GEMINI_API_KEY"]
async fn gemini_4() {
    let key = key("GEMINI_API_KEY");
    let model = "gemini-4-hydrogen";
    let provider = GeminiProvider::new(key.clone());
    let models = provider.list_available_models().await;
    println!("Gemini models: {models:?}");
    assert!(models.iter().any(|m| m == model), "{models:?}");
    check_analysis(model, provider.generate_metadata(&analysis(model)).await);
    check_tool_chat("gemini", &key, model).await;
    // The other Gemini 4 models, and the fallback, with a text request each.
    for other in [
        Some("gemini-helium"),
        Some("gemini-4-neon"),
        Some("gemini-4-carbon"),
        None,
    ] {
        let text = provider
            .generate_text(other, "Be brief.", "Say hello.")
            .await;
        println!("{other:?} text: {text:?}");
        assert!(text.is_some(), "{other:?} gave no text");
    }
}
