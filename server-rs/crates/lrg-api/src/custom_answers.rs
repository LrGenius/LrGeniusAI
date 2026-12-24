//! The stored answers to the user's custom fields
//! ([`lrg_providers::custom_fields`]).
//!
//! Stored with the photo as one JSON object by field id, apart from the text
//! fields: which fields exist is the user's choice and changes, and where an
//! answer is written in Lightroom is the plugin's business.
//!
//! `/v1/index/unprocessed` and the indexing routes both ask [`unanswered`],
//! for the reason given in [`crate::text_fields`].

use std::collections::BTreeMap;

use lrg_providers::custom_fields::{is_still_valid, Answers, CustomField};
use lrg_store::meta;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredAnswer {
    /// The field's name when it was answered.
    pub name: String,
    pub values: Vec<String>,
    /// The answer this one replaced. The plugin compares it with the photo's
    /// keywords: a value that is neither is the user's correction and stays.
    #[serde(default)]
    pub previous: Vec<String>,
    /// The run that gave the answer (the caller's `run_id`).
    #[serde(default)]
    pub run: Option<String>,
}

pub(crate) type StoredAnswers = BTreeMap<String, StoredAnswer>;

/// The answers a photo has. Unreadable ones count as none, so the next run
/// asks again.
pub(crate) fn stored_in(metadata: &Map<String, Value>) -> StoredAnswers {
    metadata
        .get(meta::CUSTOM_FIELDS_FIELD)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|s| {
            serde_json::from_str(s)
                .map_err(|e| log::warn!("Stored custom field answers are unreadable: {e}"))
                .ok()
        })
        .unwrap_or_default()
}

/// The fields of `requested` a run has to ask about for this photo.
///
/// Unlike the text fields this does not depend on `fill_missing_fields`: the
/// user picked these fields for this run, and a photo described long before
/// they existed is the usual case.
pub(crate) fn unanswered(
    requested: &[CustomField],
    metadata: Option<&Map<String, Value>>,
    regenerate: bool,
) -> Vec<CustomField> {
    let stored = metadata
        .filter(|_| !regenerate && !requested.is_empty())
        .map(stored_in)
        .unwrap_or_default();
    requested
        .iter()
        .filter(|field| {
            !stored
                .get(&field.id)
                .is_some_and(|answer| is_still_valid(field, &answer.values))
        })
        .cloned()
        .collect()
}

/// Takes back what the photo's last run answered: the user turned it down in
/// the review. A field without an earlier answer is asked again next time.
pub(crate) fn discard_last_run(metadata: &mut Map<String, Value>) {
    let run = metadata
        .get(meta::GENERATED_RUN_FIELD)
        .and_then(Value::as_str)
        .map(str::to_string);
    if run.is_none() {
        return;
    }
    let mut stored = stored_in(metadata);
    stored.retain(|_, answer| {
        if answer.run != run {
            return true;
        }
        answer.values = std::mem::take(&mut answer.previous);
        answer.run = None;
        !answer.values.is_empty()
    });
    write(metadata, &stored);
}

fn write(metadata: &mut Map<String, Value>, stored: &StoredAnswers) {
    if stored.is_empty() {
        metadata.remove(meta::CUSTOM_FIELDS_FIELD);
    } else {
        metadata.insert(
            meta::CUSTOM_FIELDS_FIELD.into(),
            json!(json!(stored).to_string()),
        );
    }
}

/// Adds a run's answers to the photo's. Fields without one keep what they had.
pub(crate) fn store(
    metadata: &mut Map<String, Value>,
    asked: &[CustomField],
    mut answers: Answers,
    run: Option<&str>,
) {
    let mut stored = stored_in(metadata);
    for field in asked {
        let Some(values) = answers.remove(&field.id) else {
            continue;
        };
        let previous = match stored.remove(&field.id) {
            // A virtual copy shares its master's row and is asked again in the
            // same run; what was there before the run is still the first one's.
            Some(old) if run.is_some() && old.run.as_deref() == run => old.previous,
            Some(old) => old.values,
            None => Vec::new(),
        };
        stored.insert(
            field.id.clone(),
            StoredAnswer {
                name: field.name.clone(),
                values,
                previous,
                run: run.map(str::to_string),
            },
        );
    }
    write(metadata, &stored);
}
