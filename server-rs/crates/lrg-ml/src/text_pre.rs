//! SigLIP2 text preprocessing: open_clip's `canonicalize` clean function
//! plus the Gemma tokenizer (`context_length` 64, `add_bos_token=False`,
//! `add_eos_token=True`, right-padded with `<pad>`=0). Ported from
//! `open_clip.tokenizer._clean_canonicalize`/`basic_clean` and the
//! `_HFTokenizerWrapper.__call__` default (non-"clips") path.
//!
//! Known gap: Python's `basic_clean` runs `ftfy.fix_text` before
//! canonicalization to repair mojibake/encoding artifacts. This port skips
//! ftfy (no equivalent crate) — a no-op for well-formed UTF-8 text, which
//! covers the overwhelming majority of search queries and keyword strings.
//! Revisit if golden text-embedding tests ever show drift traceable to
//! malformed input.

use crate::gemma_bpe::GemmaBpe;

pub const CONTEXT_LENGTH: usize = 64;

const PAD: i64 = 0;
const EOS: i64 = 1;

const PUNCTUATION: &str = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";

fn html_unescape(s: &str) -> String {
    // Matches Python's html.unescape for the handful of entities that show
    // up in real captions/keywords; full HTML5 entity tables are overkill
    // for this input class.
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

/// Port of `basic_clean` (minus ftfy, see module docs).
fn basic_clean(text: &str) -> String {
    html_unescape(&html_unescape(text)).trim().to_string()
}

/// Port of `canonicalize_text` / `_clean_canonicalize`.
fn canonicalize(text: &str) -> String {
    let text = text.replace('_', " ");
    let stripped: String = text.chars().filter(|c| !PUNCTUATION.contains(*c)).collect();
    let lower = stripped.to_lowercase();
    lower.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn clean_text(text: &str) -> String {
    canonicalize(&basic_clean(text))
}

#[derive(Debug, thiserror::Error)]
pub enum TokenizeError {
    #[error("failed to load tokenizer: {0}")]
    Load(String),
}

pub struct SiglipTokenizer {
    bpe: GemmaBpe,
}

impl SiglipTokenizer {
    pub fn from_file(path: &std::path::Path) -> Result<Self, TokenizeError> {
        let json = std::fs::read(path).map_err(|e| TokenizeError::Load(e.to_string()))?;
        let bpe = GemmaBpe::from_json(&json).map_err(TokenizeError::Load)?;
        Ok(SiglipTokenizer { bpe })
    }

    /// Tokenize a batch of texts into `[batch, CONTEXT_LENGTH]` i64 ids
    /// (row-major), ready for the ONNX text tower's `input_ids` input.
    ///
    /// Each row is the text, cut so that `<eos>` still fits, then `<eos>` and
    /// padding; no `<bos>` (HF's `truncation=True, max_length=64` with
    /// `add_bos_token=False, add_eos_token=True`).
    pub fn encode_batch(&self, texts: &[String]) -> Vec<i64> {
        let mut out = Vec::with_capacity(texts.len() * CONTEXT_LENGTH);
        for (row, text) in (1..).zip(texts) {
            let ids = self.bpe.encode(&clean_text(text));
            out.extend(ids.into_iter().take(CONTEXT_LENGTH - 1).map(i64::from));
            out.push(EOS);
            out.resize(row * CONTEXT_LENGTH, PAD);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_matches_python_semantics() {
        assert_eq!(clean_text("A Photo_of a CAT!"), "a photo of a cat");
        assert_eq!(clean_text("  multiple   spaces  "), "multiple spaces");
        assert_eq!(clean_text("caf\u{e9} & bar"), "café bar");
    }

    #[test]
    fn html_entities_are_unescaped_before_canonicalization() {
        assert_eq!(clean_text("Tom &amp; Jerry"), "tom jerry");
    }
}
