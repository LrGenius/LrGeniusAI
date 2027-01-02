//! Our own Gemma tokenizer against the `tokenizers` crate, which reads the
//! whole `tokenizer.json`. Needs the SigLIP2 tokenizer; see `goldens.rs` for
//! where it is looked up and how a skip becomes a failure.

use lrg_ml::text_pre::{clean_text, SiglipTokenizer, CONTEXT_LENGTH};
use tokenizers::{PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};

mod common;

#[test]
fn encodes_like_the_tokenizers_crate() {
    let path = lrg_ml::model_paths::resolve().tokenizer_json;
    if !common::assets_ready(
        "siglip",
        path.is_file(),
        &format!("SigLIP2 tokenizer not found at {}", path.display()),
    ) {
        return;
    }
    let ours = SiglipTokenizer::from_file(&path).unwrap();
    let mut reference = Tokenizer::from_file(&path).unwrap();
    reference
        .with_truncation(Some(TruncationParams {
            max_length: CONTEXT_LENGTH,
            ..Default::default()
        }))
        .unwrap();
    reference.with_padding(Some(PaddingParams {
        strategy: PaddingStrategy::Fixed(CONTEXT_LENGTH),
        pad_token: "<pad>".into(),
        ..Default::default()
    }));

    let mut texts: Vec<String> = [
        "",
        " ",
        "a photo of a dog on a beach at sunset",
        "Stra\u{df}e im Nebel, M\u{fc}nchen 1999",
        "\u{39f}\u{394}\u{39f}\u{3a3} \u{130}stanbul",
        "\u{5915}\u{65e5}\u{306e}\u{30d3}\u{30fc}\u{30c1}\u{306b}\u{3044}\u{308b}\u{72ac}",
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
        "\u{1}\u{2}x\u{7f}\u{e000}\u{10ffff}",
        "a\u{a0}b\u{3000}c\u{2581}d",
        "&amp;lt;eos&amp;gt; <eos> <pad> </b>",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ]
    .map(String::from)
    .into();
    texts.push("bird in flight over the lake ".repeat(40));

    // Every token of the vocabulary once, several to a text: covers every
    // script and nearly all merges.
    let mut vocabulary: Vec<(String, u32)> = reference.get_vocab(true).into_iter().collect();
    vocabulary.sort_by_key(|(_, id)| *id);
    for (at, some) in vocabulary.chunks(7).enumerate() {
        let separator = if at % 2 == 0 { " " } else { "" };
        let tokens: Vec<&str> = some.iter().map(|(token, _)| token.as_str()).collect();
        texts.push(tokens.join(separator));
    }

    // The one known difference: runs of U+2581 are added tokens, which the crate
    // cuts out of the text before anything else. Nobody searches for them.
    texts.retain(|t| !clean_text(t).contains("\u{2581}\u{2581}"));
    assert!(texts.len() > 36_000);

    let cleaned: Vec<String> = texts.iter().map(|t| clean_text(t)).collect();
    let expected = reference.encode_batch(cleaned, true).unwrap();
    let got = ours.encode_batch(&texts);
    assert_eq!(got.len(), texts.len() * CONTEXT_LENGTH);
    let mut wrong = Vec::new();
    for ((text, want), got) in texts.iter().zip(&expected).zip(got.chunks(CONTEXT_LENGTH)) {
        if !want
            .get_ids()
            .iter()
            .map(|id| i64::from(*id))
            .eq(got.iter().copied())
        {
            wrong.push(text);
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} differ: {:?}",
        wrong.len(),
        texts.len(),
        &wrong[..wrong.len().min(10)]
    );
}
