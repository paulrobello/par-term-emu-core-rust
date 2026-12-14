//! Duplicate-rejecting JSON value parsing for hook frames (IMP-002).
//!
//! serde_json's default [`serde_json::Value`] parse keeps the last of a
//! repeated object key silently, and its `Deserialize` impl applies that
//! rule at EVERY depth. A frame like
//! `{"params":{"pane_id":"%1","pane_id":"%0"}}` therefore binds whichever
//! value the parser happened to keep — a parser-differential surface: any
//! second reader of the same line can disagree with the door about what
//! the frame carried. Hook frames parse through [`parse_value`], which
//! refuses a repeated key at any depth.

use serde::de::{self, Deserializer as _, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;

/// Why a strict parse failed: a repeated object key, or ordinary JSON
/// syntax.
#[derive(Debug, PartialEq, Eq)]
pub enum StrictJsonError {
    /// An object repeated a key; the payload is that key's name.
    DuplicateKey(String),
    /// The line is not valid JSON; the payload is serde_json's message.
    Syntax(String),
}

impl fmt::Display for StrictJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StrictJsonError::DuplicateKey(key) => write!(f, "duplicate key: {key}"),
            StrictJsonError::Syntax(message) => write!(f, "{message}"),
        }
    }
}

/// Parse `line` as JSON, refusing objects that repeat a key at any depth.
pub fn parse_value(line: &str) -> Result<Value, StrictJsonError> {
    let mut de = serde_json::Deserializer::from_str(line);
    match de.deserialize_any(StrictValueVisitor) {
        Ok(value) => Ok(value.0),
        Err(err) => {
            let text = err.to_string();
            if err.is_data() {
                if let Some(key) = text
                    .strip_prefix("duplicate key: ")
                    .and_then(|rest| rest.split(" at line").next())
                {
                    return Err(StrictJsonError::DuplicateKey(key.to_string()));
                }
            }
            // serde_json appends " at line L column C" to syntax errors;
            // the door's replies have always carried that suffix.
            Err(StrictJsonError::Syntax(text))
        }
    }
}

/// A [`Value`] newtype whose `Deserialize` routes every nested object
/// through the duplicate check — `serde_json::Value` itself would silently
/// keep the last of a repeated nested key.
#[derive(Debug, PartialEq)]
pub struct StrictValue(pub Value);

impl<'de> serde::Deserialize<'de> for StrictValue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StrictValueVisitor)
    }
}

/// The visitor behind [`parse_value`]: every value type mirrors
/// `serde_json::Value`'s own, except maps, which reject a repeated key.
struct StrictValueVisitor;

impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = StrictValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Bool(v)))
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Number(v.into())))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Number(v.into())))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<StrictValue, E> {
        let n = serde_json::Number::from_f64(v)
            .ok_or_else(|| de::Error::custom("non-finite number"))?;
        Ok(StrictValue(Value::Number(n)))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::String(v.to_owned())))
    }

    fn visit_unit<E: de::Error>(self) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_none<E: de::Error>(self) -> Result<StrictValue, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_some<D: de::Deserializer<'de>>(self, d: D) -> Result<StrictValue, D::Error> {
        d.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<StrictValue, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = access.next_element::<StrictValue>()? {
            items.push(item.0);
        }
        Ok(StrictValue(Value::Array(items)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<StrictValue, A::Error> {
        let mut map = serde_json::Map::new();
        while let Some((key, value)) = access.next_entry::<String, StrictValue>()? {
            if map.insert(key.clone(), value.0).is_some() {
                return Err(de::Error::custom(format!("duplicate key: {key}")));
            }
        }
        Ok(StrictValue(Value::Object(map)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IMP-002: a repeated key refuses with its name, at the envelope,
    /// nested inside params, and inside array elements.
    #[test]
    fn duplicate_keys_refuse_with_the_key_name_at_any_depth() {
        let err = parse_value(r#"{"id":1,"id":2,"method":"x"}"#).expect_err("duplicate id refused");
        assert_eq!(err, StrictJsonError::DuplicateKey("id".to_string()));
        let err = parse_value(r#"{"params":{"pane_id":"%1","pane_id":"%0"}}"#)
            .expect_err("duplicate pane_id refused");
        assert_eq!(err, StrictJsonError::DuplicateKey("pane_id".to_string()));
        let err =
            parse_value(r#"{"params":{"a":{"b":1,"b":2}}}"#).expect_err("nested duplicate refused");
        assert_eq!(err, StrictJsonError::DuplicateKey("b".to_string()));
        let err = parse_value(r#"{"list":[{"k":1,"k":2}]}"#)
            .expect_err("duplicate inside an array element refused");
        assert_eq!(err, StrictJsonError::DuplicateKey("k".to_string()));
    }

    /// Ordinary JSON parses to the same value serde_json's default reader
    /// produces.
    #[test]
    fn ordinary_json_parses_identically_to_the_default_reader() {
        let line = r#"{"id":7,"method":"pane.report_agent","params":{"pane_id":"%0","seq":9,"flags":[true,null,1.5,"x"]}}"#;
        let strict = parse_value(line).expect("no duplicate keys");
        let default: Value = serde_json::from_str(line).expect("default parse");
        assert_eq!(strict, default);
    }
}
