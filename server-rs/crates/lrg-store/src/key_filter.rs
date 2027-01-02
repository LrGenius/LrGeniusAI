//! Reads only some fields of a metadata JSON object.
//!
//! A photo's metadata has dozens of fields and most questions need a handful.
//! Skipping the others while parsing saves building them just to drop them.

use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value};

struct Keep<'a>(&'a [&'a str]);

impl<'de> DeserializeSeed<'de> for Keep<'_> {
    type Value = Map<String, Value>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Keep<'_> {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a metadata object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
        let mut kept = Map::new();
        while let Some(key) = access.next_key::<std::borrow::Cow<str>>()? {
            if self.0.contains(&key.as_ref()) {
                kept.insert(key.into_owned(), access.next_value()?);
            } else {
                access.next_value::<IgnoredAny>()?;
            }
        }
        Ok(kept)
    }
}

/// The fields of the JSON object `json` named in `keys`. Empty for anything
/// that is not an object, like every other read of the metadata column.
pub(crate) fn parse(json: &str, keys: &[&str]) -> Map<String, Value> {
    let mut deserializer = serde_json::Deserializer::from_str(json);
    Keep(keys)
        .deserialize(&mut deserializer)
        .and_then(|kept| deserializer.end().map(|()| kept))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_named_top_level_fields() {
        let json = r#"{"a": "x\ny", "b": {"a": 1}, "c": [1, {"a": 2}], "d": null, "\u0065": 5}"#;
        let got = parse(json, &["a", "d", "e", "missing"]);
        let want = serde_json::json!({"a": "x\ny", "d": null, "e": 5});
        assert_eq!(Value::Object(got), want);
    }

    #[test]
    fn broken_or_other_json_is_empty() {
        for json in ["", "null", "[1]", r#"{"a": 1"#, r#"{"a": 1} x"#] {
            assert!(parse(json, &["a"]).is_empty(), "{json}");
        }
    }
}
