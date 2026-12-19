//! Which text fields (title, caption, alt text, keywords) a metadata run writes.
//!
//! `/v1/index/unprocessed` says which photos still lack text, and the indexing
//! routes decide what to generate for one. Both ask here: if they disagreed, a
//! photo would be offered on every run and never be finished.

use lrg_store::meta;
use serde_json::{Map, Value};

/// A set of the fields the `metadata` task writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextFields {
    pub title: bool,
    pub caption: bool,
    pub alt_text: bool,
    pub keywords: bool,
}

impl TextFields {
    /// The fields named in `names`; anything else is ignored.
    pub fn from_names<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Self {
        let mut set = Self::default();
        for name in names {
            match name.as_ref().trim() {
                "title" => set.title = true,
                "caption" => set.caption = true,
                "alt_text" => set.alt_text = true,
                "keywords" => set.keywords = true,
                _ => {}
            }
        }
        set
    }

    /// The fields a stored photo has text in. Blanks count as empty: some
    /// cameras write a caption of nothing but spaces.
    pub fn stored_in(metadata: &Map<String, Value>) -> Self {
        let has = |key: &str| {
            metadata.get(key).is_some_and(|v| match v {
                Value::String(s) => !s.trim().is_empty(),
                Value::Bool(b) => *b,
                Value::Null => false,
                _ => true,
            })
        };
        Self {
            title: has("title"),
            caption: has("caption"),
            alt_text: has("alt_text"),
            keywords: has("keywords"),
        }
    }

    pub fn names(self) -> Vec<&'static str> {
        [
            (self.title, "title"),
            (self.caption, "caption"),
            (self.alt_text, "alt_text"),
            (self.keywords, "keywords"),
        ]
        .into_iter()
        .filter_map(|(is_set, name)| is_set.then_some(name))
        .collect()
    }

    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// The fields a stored list names ([`meta::GENERATED_FIELDS_FIELD`]).
    pub fn generated_in(metadata: &Map<String, Value>) -> Self {
        let names = metadata
            .get(meta::GENERATED_FIELDS_FIELD)
            .and_then(Value::as_array);
        Self::from_names(names.into_iter().flatten().filter_map(Value::as_str))
    }

    /// These fields and those in `other`.
    pub fn and(self, other: Self) -> Self {
        Self {
            title: self.title || other.title,
            caption: self.caption || other.caption,
            alt_text: self.alt_text || other.alt_text,
            keywords: self.keywords || other.keywords,
        }
    }

    /// These fields except those in `other`.
    pub fn without(self, other: Self) -> Self {
        Self {
            title: self.title && !other.title,
            caption: self.caption && !other.caption,
            alt_text: self.alt_text && !other.alt_text,
            keywords: self.keywords && !other.keywords,
        }
    }
}

/// The fields to generate for one photo.
///
/// A photo with no text at all gets everything the run asks for, and so does
/// every photo of a run that regenerates. A photo that has some text is left
/// alone unless the run fills gaps (`fill_missing`): then only the requested
/// fields that are empty are generated, both in the index (`stored`) and in
/// Lightroom (`in_catalog`, what the plugin says the photo has there).
pub(crate) fn to_generate(
    requested: TextFields,
    stored: TextFields,
    in_catalog: TextFields,
    regenerate: bool,
    fill_missing: bool,
) -> TextFields {
    if regenerate || stored.is_empty() {
        requested
    } else if fill_missing {
        requested.without(stored).without(in_catalog)
    } else {
        TextFields::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(names: &[&str]) -> TextFields {
        TextFields::from_names(names)
    }

    #[test]
    fn a_photo_without_text_gets_everything_asked_for() {
        let asked = set(&["title", "keywords"]);
        for fill in [false, true] {
            // What Lightroom has does not matter here: replacing or appending
            // is the user's "Write" setting, as it always was.
            let got = to_generate(asked, set(&[]), set(&["title"]), false, fill);
            assert_eq!(got, asked);
        }
    }

    #[test]
    fn a_photo_with_some_text_is_filled_only_when_the_run_says_so() {
        let asked = set(&["title", "caption", "alt_text", "keywords"]);
        let stored = set(&["keywords"]);
        assert!(to_generate(asked, stored, set(&[]), false, false).is_empty());
        assert_eq!(
            to_generate(asked, stored, set(&[]), false, true).names(),
            ["title", "caption", "alt_text"]
        );
        assert_eq!(
            to_generate(asked, stored, set(&["caption"]), false, true).names(),
            ["title", "alt_text"]
        );
    }

    #[test]
    fn filling_never_adds_a_field_that_was_not_asked_for() {
        let got = to_generate(set(&["title"]), set(&["keywords"]), set(&[]), false, true);
        assert_eq!(got.names(), ["title"]);
        assert!(to_generate(
            set(&["keywords"]),
            set(&["keywords"]),
            set(&[]),
            false,
            true
        )
        .is_empty());
    }

    #[test]
    fn regenerating_ignores_what_is_there() {
        let asked = set(&["title", "caption"]);
        let got = to_generate(asked, asked, asked, true, true);
        assert_eq!(got, asked);
    }

    #[test]
    fn blanks_are_not_text() {
        let Value::Object(m) = json!({
            "title": "   ", "caption": "", "alt_text": null, "keywords": "[\"dog\"]"
        }) else {
            unreachable!()
        };
        assert_eq!(TextFields::stored_in(&m).names(), ["keywords"]);
    }
}
