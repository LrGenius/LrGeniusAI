//! Custom fields: questions the user puts to the model about every photo,
//! each with the answers the user allows (issue #530).
//!
//! Everything about a field that a provider needs is here — the definition and
//! its checks, the response schema, the prompt text and the reading of the
//! answer — because they have to agree: the prompt names the values the schema
//! permits, and the reader accepts exactly those. OpenAI's strict mode drops
//! the array bounds and some servers ignore the schema altogether, so the
//! schema is never trusted; [`read_answers`] checks every answer again.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// The response property that holds the answers, one property per field.
pub const RESPONSE_KEY: &str = "fields";

/// The list entry a model picks when no value fits. In the schema only for a
/// field that may stay empty: without a way out, a grammar makes the model
/// name a value that is not in the photo.
pub const NO_ANSWER: &str = "(none of these)";

/// Most fields one run may ask for.
pub const MAX_FIELDS: usize = 20;
/// Most values a field's list may hold. The whole list is in the prompt and in
/// the decoding grammar.
pub const MAX_VALUES: usize = 100;
/// Longest name of a field or a value, and longest short answer.
pub const MAX_NAME_CHARS: usize = 100;
/// Longest instruction or definition of a value.
pub const MAX_TEXT_CHARS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// One value of the list.
    OneOf,
    /// Any number of values of the list.
    ManyOf,
    /// Short answers that are read off the photo, such as a player's number.
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldValue {
    pub name: String,
    /// When the value applies, in the user's words.
    #[serde(default)]
    pub definition: String,
    /// Whether the plugin writes it as a keyword. Off for a "no" nobody wants
    /// on thousands of photos; the answer is stored either way.
    #[serde(default = "yes")]
    pub keyword: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomField {
    /// Stays the same when the user renames the field; answers are stored
    /// under it.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub instruction: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub values: Vec<FieldValue>,
    /// Whether "nothing" is an answer.
    #[serde(default = "yes")]
    pub allow_empty: bool,
    /// [`FieldKind::Text`]: only digits count as an answer.
    #[serde(default)]
    pub digits_only: bool,
    /// [`FieldKind::Text`]: the longest answer that is accepted.
    #[serde(default)]
    pub max_length: Option<usize>,
    /// The keyword the plugin files the answers under; empty means the
    /// field's name.
    #[serde(default)]
    pub parent_keyword: String,
}

fn yes() -> bool {
    true
}

/// Reads and checks the field definitions of a request.
///
/// The messages are shown to the user, who wrote the definitions, so each one
/// names the field and what to change.
pub fn parse_fields(raw: &str) -> Result<Vec<CustomField>, String> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut fields: Vec<CustomField> =
        serde_json::from_str(raw).map_err(|e| format!("custom_fields is not valid: {e}"))?;
    check_fields(&mut fields)?;
    Ok(fields)
}

/// Trims and checks field definitions that belong together.
pub fn check_fields(fields: &mut [CustomField]) -> Result<(), String> {
    if fields.len() > MAX_FIELDS {
        return Err(format!(
            "A run can have at most {MAX_FIELDS} custom fields, this one has {}.",
            fields.len()
        ));
    }
    let mut ids = HashSet::new();
    for field in fields {
        field.id = field.id.trim().to_string();
        field.name = field.name.trim().to_string();
        field.instruction = field.instruction.trim().to_string();
        field.parent_keyword = field.parent_keyword.trim().to_string();
        for value in &mut field.values {
            value.name = value.name.trim().to_string();
            value.definition = value.definition.trim().to_string();
        }
        check_field(field)?;
        if !ids.insert(field.id.clone()) {
            return Err(format!("Two custom fields have the id \"{}\".", field.id));
        }
    }
    Ok(())
}

fn check_field(field: &CustomField) -> Result<(), String> {
    let name = &field.name;
    if name.is_empty() || field.id.is_empty() {
        return Err("Every custom field needs a name and an id.".to_string());
    }
    let too_long = |text: &str, limit: usize| text.chars().count() > limit;
    if too_long(name, MAX_NAME_CHARS) || too_long(&field.parent_keyword, MAX_NAME_CHARS) {
        return Err(format!(
            "The name and the parent keyword of a custom field can have at most \
             {MAX_NAME_CHARS} characters: \"{name}\"."
        ));
    }
    if too_long(&field.instruction, MAX_TEXT_CHARS) {
        return Err(format!(
            "The instruction of the custom field \"{name}\" is longer than {MAX_TEXT_CHARS} \
             characters. Shorten it."
        ));
    }
    if field.kind == FieldKind::Text {
        if field
            .max_length
            .is_some_and(|n| n == 0 || n > MAX_NAME_CHARS)
        {
            return Err(format!(
                "The longest answer of the custom field \"{name}\" must be between 1 and \
                 {MAX_NAME_CHARS} characters."
            ));
        }
        return Ok(());
    }
    if field.values.is_empty() {
        return Err(format!(
            "The custom field \"{name}\" has no values to choose from. Add some."
        ));
    }
    if field.values.len() > MAX_VALUES {
        return Err(format!(
            "The custom field \"{name}\" has {} values; at most {MAX_VALUES} are possible.",
            field.values.len()
        ));
    }
    let mut seen = HashSet::new();
    for value in &field.values {
        if value.name.is_empty() {
            return Err(format!(
                "The custom field \"{name}\" has a value without a name."
            ));
        }
        if too_long(&value.name, MAX_NAME_CHARS) || too_long(&value.definition, MAX_TEXT_CHARS) {
            return Err(format!(
                "The value \"{}\" of the custom field \"{name}\" is too long.",
                value.name
            ));
        }
        if same(&value.name, NO_ANSWER) || !seen.insert(value.name.to_lowercase()) {
            return Err(format!(
                "The custom field \"{name}\" cannot have the value \"{}\" {}.",
                value.name,
                if same(&value.name, NO_ANSWER) {
                    "because it stands for an empty answer"
                } else {
                    "twice"
                }
            ));
        }
    }
    Ok(())
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The property name each field answers under, in the order of `fields`.
///
/// Made from the field's name, because a model answers `room_type` better than
/// `field_3`, but only of characters every provider allows in one.
fn response_keys(fields: &[CustomField]) -> Vec<String> {
    let mut used = HashSet::new();
    fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            let mut slug = String::new();
            for c in field.name.chars() {
                if c.is_ascii_alphanumeric() {
                    slug.push(c.to_ascii_lowercase());
                } else if !slug.is_empty() && !slug.ends_with('_') {
                    slug.push('_');
                }
            }
            slug.truncate(40);
            let slug = slug.trim_end_matches('_');
            let mut key = if slug.is_empty() || slug.starts_with(|c: char| c.is_ascii_digit()) {
                format!("field_{}", i + 1)
            } else {
                slug.to_string()
            };
            while !used.insert(key.clone()) {
                key = format!("{key}_{}", i + 1);
            }
            key
        })
        .collect()
}

/// The schema of [`RESPONSE_KEY`], `None` without fields. `gemini` writes the
/// type names the way Gemini's schema wants them.
pub fn response_schema(fields: &[CustomField], gemini: bool) -> Option<Value> {
    if fields.is_empty() {
        return None;
    }
    let ty = |name: &str| {
        if gemini {
            name.to_uppercase()
        } else {
            name.to_string()
        }
    };
    let keys = response_keys(fields);
    let mut properties = Map::new();
    for (key, field) in keys.iter().zip(fields) {
        let mut names: Vec<&str> = field.values.iter().map(|v| v.name.as_str()).collect();
        let schema = match field.kind {
            FieldKind::OneOf => {
                if field.allow_empty {
                    names.push(NO_ANSWER);
                }
                json!({"type": ty("string"), "enum": names})
            }
            FieldKind::ManyOf | FieldKind::Text => {
                let items = if field.kind == FieldKind::ManyOf {
                    json!({"type": ty("string"), "enum": names})
                } else {
                    json!({"type": ty("string")})
                };
                let mut list = json!({"type": ty("array"), "items": items});
                if !field.allow_empty {
                    list["minItems"] = json!(1);
                }
                list
            }
        };
        properties.insert(key.clone(), schema);
    }
    let mut schema = json!({
        "type": ty("object"), "properties": properties, "required": keys,
    });
    if !gemini {
        schema["additionalProperties"] = json!(false);
    }
    Some(schema)
}

/// What the prompt says about the fields. The same for every photo of a run,
/// so it belongs to the prompt's stable half.
pub fn prompt_text(fields: &[CustomField]) -> Option<String> {
    if fields.is_empty() {
        return None;
    }
    let mut text = format!(
        "Answer the following questions about the photo as a whole in `{RESPONSE_KEY}`. Give \
         listed values exactly as they are written here, never translated:"
    );
    for (key, field) in response_keys(fields).iter().zip(fields) {
        text.push_str(&format!("\n- `{key}` ({})", field.name));
        if !field.instruction.is_empty() {
            text.push_str(&format!(": {}", field.instruction));
        }
        text.push_str(match field.kind {
            FieldKind::OneOf => "\n  Choose the one value that fits best:",
            FieldKind::ManyOf => "\n  List every value that applies:",
            FieldKind::Text if field.digits_only => {
                "\n  List each number you can read in the photo, digits only."
            }
            FieldKind::Text => "\n  List each short answer on its own.",
        });
        if field.kind != FieldKind::Text {
            for value in &field.values {
                text.push_str(&format!("\n  - {}", value.name));
                if !value.definition.is_empty() {
                    text.push_str(&format!(": {}", value.definition));
                }
            }
        }
        if field.allow_empty {
            text.push_str(match field.kind {
                FieldKind::OneOf => {
                    "\n  - (none of these): when no value fits or the photo does not show it. Do \
                     not guess."
                }
                _ => {
                    "\n  Return an empty list when the photo does not clearly show it. Do not \
                     guess."
                }
            });
        }
    }
    Some(text)
}

/// The answers of one photo, by field id. An empty list is an answer
/// ("nothing applies"); a field without a usable answer is not in the map.
pub type Answers = BTreeMap<String, Vec<String>>;

/// Reads the fields' answers out of a model's response.
///
/// The second part is for the user: the fields that got no usable answer, and
/// single values that were dropped.
pub fn read_answers(fields: &[CustomField], parsed: &Value) -> (Answers, Option<String>) {
    let mut answers = Answers::new();
    let mut unanswered = Vec::new();
    let mut dropped = Vec::new();
    let given = parsed.get(RESPONSE_KEY).unwrap_or(&Value::Null);

    for (key, field) in response_keys(fields).iter().zip(fields) {
        let raw: Vec<String> = match given.get(key) {
            Some(Value::Array(items)) => items.iter().filter_map(scalar_text).collect(),
            Some(value) => scalar_text(value).into_iter().collect(),
            None => {
                unanswered.push(field.name.as_str());
                continue;
            }
        };
        let mut said_none = false;
        let mut values: Vec<String> = Vec::new();
        let mut rejected = Vec::new();
        for text in raw {
            if same(&text, NO_ANSWER) {
                said_none = true;
                continue;
            }
            match accept(field, &text) {
                Some(value) if values.contains(&value) => {}
                Some(value) => values.push(value),
                None => rejected.push(text),
            }
        }
        // Several values for a single choice is no decision; taking the first
        // would be ours, not the model's.
        let undecided = field.kind == FieldKind::OneOf && values.len() > 1;
        let nothing_usable = values.is_empty()
            && (!field.allow_empty
                || !rejected.is_empty()
                || (field.kind == FieldKind::OneOf && !said_none));
        if undecided || nothing_usable {
            unanswered.push(field.name.as_str());
            continue;
        }
        if !rejected.is_empty() {
            dropped.push(format!("{} ({})", field.name, rejected.join(", ")));
        }
        answers.insert(field.id.clone(), values);
    }

    let mut problems = Vec::new();
    if !unanswered.is_empty() {
        problems.push(format!(
            "the model gave no usable answer for the custom fields: {}. Existing values were \
             kept. Try this photo again with another model, or make the field's instruction \
             clearer.",
            unanswered.join(", ")
        ));
    }
    if !dropped.is_empty() {
        problems.push(format!(
            "values that the custom field does not allow were left out: {}.",
            dropped.join("; ")
        ));
    }
    (
        answers,
        (!problems.is_empty()).then(|| problems.join(" Also, ")),
    )
}

/// Whether `values`, stored by an earlier run, would still be an answer to
/// `field`. No longer true once a value was taken off the list.
pub fn is_still_valid(field: &CustomField, values: &[String]) -> bool {
    if values.is_empty() {
        return field.allow_empty;
    }
    (field.kind != FieldKind::OneOf || values.len() == 1)
        && values.iter().all(|v| accept(field, v).is_some())
}

/// A string or a number (a player's number often comes as one), not blank.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `text` as the field stores it: a listed value in the user's spelling, or a
/// short answer that passes the field's rules.
fn accept(field: &CustomField, text: &str) -> Option<String> {
    if field.kind != FieldKind::Text {
        return field
            .values
            .iter()
            .find(|v| same(&v.name, text))
            .map(|v| v.name.clone());
    }
    let text = if field.digits_only {
        // "#10" and "No. 10" are how a number is written, not another answer.
        let text = text.trim_start_matches(['#', '№']).trim();
        text.strip_prefix("No.").unwrap_or(text).trim()
    } else {
        text
    };
    let fits = !text.is_empty()
        && text.chars().count() <= field.max_length.unwrap_or(MAX_NAME_CHARS)
        && (!field.digits_only || text.chars().all(|c| c.is_ascii_digit()));
    fits.then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(value: Value) -> Vec<CustomField> {
        parse_fields(&value.to_string()).unwrap()
    }

    fn sports() -> Vec<CustomField> {
        fields(json!([
            {"id": "f1", "name": "Scene", "kind": "one_of", "allow_empty": false,
             "values": [{"name": "Goal", "definition": "the ball is in the net"},
                        {"name": "Duel"}]},
            {"id": "f2", "name": "Teams", "kind": "many_of",
             "values": [{"name": "Reds"}, {"name": "Blues"}]},
            {"id": "f3", "name": "Player number", "kind": "text",
             "digits_only": true, "max_length": 2},
            {"id": "f4", "name": "Weather", "kind": "one_of", "values": [{"name": "Rain"}]},
        ]))
    }

    fn read(answer: Value) -> (Answers, Option<String>) {
        read_answers(&sports(), &json!({"fields": answer}))
    }

    #[test]
    fn a_choice_is_an_enum_and_only_an_optional_one_has_a_way_out() {
        let schema = response_schema(&sports(), false).unwrap();
        assert_eq!(
            schema["required"],
            json!(["scene", "teams", "player_number", "weather"])
        );
        let props = &schema["properties"];
        assert_eq!(props["scene"]["enum"], json!(["Goal", "Duel"]));
        assert_eq!(props["weather"]["enum"], json!(["Rain", NO_ANSWER]));
        assert_eq!(props["teams"]["items"]["enum"], json!(["Reds", "Blues"]));
        assert!(props["teams"].get("minItems").is_none());
        assert_eq!(props["player_number"]["type"], "array");
    }

    #[test]
    fn gemini_gets_the_same_shape_in_its_own_spelling() {
        let schema = response_schema(&sports(), true).unwrap();
        assert_eq!(schema["type"], "OBJECT");
        assert!(schema.get("additionalProperties").is_none());
        assert_eq!(schema["properties"]["scene"]["type"], "STRING");
        assert_eq!(schema["properties"]["teams"]["type"], "ARRAY");
    }

    #[test]
    fn property_names_are_plain_and_never_collide() {
        let list = fields(json!([
            {"id": "a", "name": "Größe & Art", "kind": "text"},
            {"id": "b", "name": "Größe / Art", "kind": "text"},
            {"id": "c", "name": "天気", "kind": "text"},
        ]));
        let keys = response_keys(&list);
        assert_eq!(keys.iter().collect::<HashSet<_>>().len(), 3, "{keys:?}");
        assert!(keys
            .iter()
            .all(|k| k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')));
    }

    #[test]
    fn the_prompt_names_every_value_and_its_definition() {
        let text = prompt_text(&sports()).unwrap();
        assert!(text.contains("Goal: the ball is in the net"), "{text}");
        assert!(text.contains("`player_number` (Player number)"), "{text}");
        assert!(text.contains(NO_ANSWER), "{text}");
        assert_eq!(prompt_text(&[]), None);
        assert_eq!(response_schema(&[], false), None);
    }

    #[test]
    fn good_answers_are_stored_in_the_users_spelling() {
        let (answers, warning) = read(json!({
            "scene": "goal", "teams": ["BLUES", "Reds", "Blues"],
            "player_number": [10, "#7"], "weather": NO_ANSWER,
        }));
        assert_eq!(warning, None);
        assert_eq!(answers["f1"], ["Goal"]);
        assert_eq!(answers["f2"], ["Blues", "Reds"]);
        assert_eq!(answers["f3"], ["10", "7"]);
        assert!(answers["f4"].is_empty());
    }

    #[test]
    fn an_answer_outside_the_list_is_reported_and_not_stored() {
        let (answers, warning) = read(json!({
            "scene": "Penalty", "teams": ["Reds", "Greens"],
            "player_number": ["1234", "ab"], "weather": NO_ANSWER,
        }));
        assert_eq!(answers.keys().collect::<Vec<_>>(), ["f2", "f4"]);
        assert_eq!(answers["f2"], ["Reds"]);
        let warning = warning.unwrap();
        assert!(warning.contains("Scene, Player number"), "{warning}");
        assert!(warning.contains("Teams (Greens)"), "{warning}");
    }

    #[test]
    fn two_values_for_a_single_choice_are_no_answer() {
        let (answers, warning) = read(json!({
            "scene": ["Goal", "Duel"], "teams": [], "player_number": [], "weather": "Rain",
        }));
        assert!(!answers.contains_key("f1"));
        assert!(answers["f2"].is_empty());
        assert!(warning.unwrap().contains("Scene"));
    }

    #[test]
    fn a_response_without_the_fields_leaves_them_all_unanswered() {
        let (answers, warning) = read_answers(&sports(), &json!({"title": "x"}));
        assert!(answers.is_empty());
        assert!(warning.unwrap().contains("Weather"));
        assert_eq!(read_answers(&[], &json!({})), (Answers::new(), None));
    }

    #[test]
    fn a_stored_answer_is_outdated_once_its_value_left_the_list() {
        let list = sports();
        let has = |i: usize, v: &[&str]| {
            is_still_valid(
                &list[i],
                &v.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        };
        assert!(has(0, &["Duel"]));
        assert!(!has(0, &["Penalty"]));
        assert!(!has(0, &[]));
        assert!(has(1, &[]));
    }

    #[test]
    fn definitions_that_cannot_work_are_refused_with_the_fields_name() {
        for (field, expected) in [
            (json!({"id": "a", "name": "Room", "kind": "one_of"}), "Room"),
            (
                json!({"id": "a", "name": "Room", "kind": "one_of",
                       "values": [{"name": "Hall"}, {"name": "hall "}]}),
                "twice",
            ),
            (
                json!({"id": "a", "name": "Room", "kind": "one_of",
                       "values": [{"name": NO_ANSWER}]}),
                "empty answer",
            ),
            (json!({"id": "a", "name": " ", "kind": "text"}), "name"),
            (
                json!({"id": "a", "name": "No", "kind": "text", "max_length": 0}),
                "No",
            ),
        ] {
            let error = parse_fields(&json!([field]).to_string()).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        let twice = json!([{"id": "a", "name": "A", "kind": "text"},
                           {"id": "a", "name": "B", "kind": "text"}]);
        assert!(parse_fields(&twice.to_string()).is_err());
        assert!(parse_fields("{").is_err());
        assert_eq!(parse_fields(" "), Ok(Vec::new()));
    }
}
