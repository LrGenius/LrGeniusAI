//! LLM provider REST clients for metadata generation, plus the
//! edit-recipe contract (`edit_recipe`) shared by all edit-capable
//! providers.

pub mod anthropic;
pub mod chat;
pub mod cloud_chat;
pub mod custom_fields;
pub mod edit_loop;
pub mod edit_recipe;
pub mod gemini;
pub mod gemini_schema;
pub mod image_encode;
pub mod keyword_taxonomy;
pub mod local;
pub mod local_chat;
pub mod local_provider;
pub mod normalize;
pub mod ollama;
pub mod openai;
pub mod openai_compatible;
pub mod prompts;
pub mod provider;
mod retry;
pub mod schema;
pub mod schema_strict;
pub mod text_llm;
pub mod types;
