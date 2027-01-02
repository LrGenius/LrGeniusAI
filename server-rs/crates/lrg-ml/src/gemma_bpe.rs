//! The Gemma tokenizer SigLIP2 reads text with, holding only what encoding
//! needs.
//!
//! The `tokenizers` crate reads the same `tokenizer.json`, but keeps the
//! vocabulary twice and the merges in a hash map: about 300 MB and a second of
//! loading for a handful of words. Encoding needs the ids of single characters
//! and the merges by id, which is 10 MB. The crate is still there as a dev
//! dependency, and `tests/tokenizer_parity.rs` compares the two.
//!
//! Only for text that went through [`crate::text_pre::clean_text`]: what the
//! file says about control tokens in the text (`<eos>`, `\n\n`) cannot occur in
//! it, so it is not implemented. Runs of a literal U+2581 could, and get other
//! ids than in the crate; nobody searches for them.

use std::borrow::Cow;
use std::collections::HashMap;

use serde::Deserialize;

/// Stands for a space in the vocabulary.
const SPACE: char = '\u{2581}';

pub(crate) struct GemmaBpe {
    /// The ids of the tokens that are one character, sorted.
    chars: Vec<(char, u32)>,
    /// The ids of the tokens `<0x00>` to `<0xFF>`, for characters without one.
    bytes: Vec<Option<u32>>,
    /// What an unknown character becomes when it has no byte tokens either.
    unknown: u32,
    /// Sorted by `pair`.
    merges: Vec<Merge>,
}

struct Merge {
    /// The ids of both halves, see [`pair`].
    pair: u64,
    /// The lowest rank is merged first.
    rank: u32,
    /// The id of the merged token.
    id: u32,
}

#[derive(Deserialize)]
struct File<'a> {
    #[serde(borrow)]
    model: Model<'a>,
}

#[derive(Deserialize)]
struct Model<'a> {
    #[serde(rename = "type")]
    kind: String,
    unk_token: String,
    byte_fallback: bool,
    fuse_unk: bool,
    #[serde(borrow)]
    vocab: HashMap<Text<'a>, u32>,
    #[serde(borrow)]
    merges: Vec<(Text<'a>, Text<'a>)>,
}

/// Borrows from the file unless the string has escapes in it.
#[derive(Deserialize, PartialEq, Eq, Hash)]
struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

impl std::borrow::Borrow<str> for Text<'_> {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl GemmaBpe {
    pub(crate) fn from_json(json: &[u8]) -> Result<Self, String> {
        let Model {
            kind,
            unk_token,
            byte_fallback,
            fuse_unk,
            vocab,
            merges,
        } = serde_json::from_slice::<File>(json)
            .map_err(|e| e.to_string())?
            .model;
        if kind != "BPE" || !byte_fallback || !fuse_unk {
            return Err("not the Gemma tokenizer".into());
        }
        let id = |token: &str| {
            vocab
                .get(token)
                .copied()
                .ok_or_else(|| format!("`{token}` is not in the vocabulary"))
        };

        let mut merged = String::new();
        let mut by_pair = Vec::with_capacity(merges.len());
        for (rank, (left, right)) in merges.iter().enumerate() {
            merged.clear();
            merged.push_str(&left.0);
            merged.push_str(&right.0);
            by_pair.push(Merge {
                pair: pair(id(&left.0)?, id(&right.0)?),
                rank: rank as u32,
                id: id(&merged)?,
            });
        }
        by_pair.sort_unstable_by_key(|m| m.pair);

        let mut chars: Vec<(char, u32)> = vocab
            .iter()
            .filter_map(|(token, id)| {
                let mut chars = token.0.chars();
                let first = chars.next()?;
                chars.next().is_none().then_some((first, *id))
            })
            .collect();
        chars.sort_unstable();

        Ok(GemmaBpe {
            chars,
            bytes: (0..=255u8)
                .map(|b| vocab.get(format!("<0x{b:02X}>").as_str()).copied())
                .collect(),
            unknown: id(&unk_token)?,
            merges: by_pair,
        })
    }

    /// The ids of `text`, without begin or end tokens.
    pub(crate) fn encode(&self, text: &str) -> Vec<u32> {
        let mut ids = self.characters(text);
        // Merges the pair with the lowest rank, the leftmost of equals, until
        // none is left. Quadratic, which for a search term does not matter.
        let mut found: Vec<Option<&Merge>> = ids
            .windows(2)
            .map(|pair| self.merge(pair[0], pair[1]))
            .collect();
        while let Some((at, merge)) = found
            .iter()
            .enumerate()
            .filter_map(|(at, merge)| Some((at, (*merge)?)))
            .min_by_key(|(at, merge)| (merge.rank, *at))
        {
            ids[at] = merge.id;
            ids.remove(at + 1);
            found.remove(at);
            if at > 0 {
                found[at - 1] = self.merge(ids[at - 1], ids[at]);
            }
            if at < found.len() {
                found[at] = self.merge(ids[at], ids[at + 1]);
            }
        }
        ids
    }

    fn characters(&self, text: &str) -> Vec<u32> {
        let mut ids = Vec::with_capacity(text.len());
        let mut unknown = false;
        for c in text.chars() {
            let c = if c == ' ' { SPACE } else { c };
            if let Ok(at) = self.chars.binary_search_by_key(&c, |(c, _)| *c) {
                // Several unknown characters in a row are one token.
                if std::mem::take(&mut unknown) {
                    ids.push(self.unknown);
                }
                ids.push(self.chars[at].1);
                continue;
            }
            let mut buffer = [0; 4];
            let bytes: Option<Vec<u32>> = c
                .encode_utf8(&mut buffer)
                .bytes()
                .map(|b| self.bytes[usize::from(b)])
                .collect();
            match bytes {
                Some(bytes) => ids.extend(bytes),
                None => unknown = true,
            }
        }
        if unknown {
            ids.push(self.unknown);
        }
        ids
    }

    fn merge(&self, left: u32, right: u32) -> Option<&Merge> {
        let pair = pair(left, right);
        let at = self.merges.binary_search_by_key(&pair, |m| m.pair).ok()?;
        Some(&self.merges[at])
    }
}

fn pair(left: u32, right: u32) -> u64 {
    u64::from(left) << 32 | u64::from(right)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = r#"{"model": {
        "type": "BPE", "unk_token": "<unk>", "byte_fallback": true, "fuse_unk": true,
        "vocab": {"<unk>": 3, "<0xC3>": 5, "<0xA9>": 6, "a": 10, "b": 11, "c": 12,
                  "\u2581": 13, "ab": 14, "bc": 15, "abc": 16, "\u2581a": 17},
        "merges": [["b", "c"], ["a", "b"], ["a", "bc"], ["\u2581", "a"]]}}"#;

    #[test]
    fn merges_by_rank_and_falls_back_to_bytes() {
        let bpe = GemmaBpe::from_json(SMALL.as_bytes()).unwrap();
        assert!(bpe.encode("").is_empty());
        assert_eq!(bpe.encode("ab"), [14]);
        // "b c" ranks before "a b", and its result merges again.
        assert_eq!(bpe.encode("abc"), [16]);
        assert_eq!(bpe.encode("b a"), [11, 17]);
        assert_eq!(bpe.encode("\u{e9}"), [5, 6]);
        assert_eq!(bpe.encode("axyb"), [10, 3, 11]);
    }

    #[test]
    fn another_kind_of_tokenizer_is_an_error() {
        assert!(GemmaBpe::from_json(SMALL.replace("BPE", "Unigram").as_bytes()).is_err());
        assert!(GemmaBpe::from_json(b"{}").is_err());
    }
}
