// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The values an agent reads from the library database and writes back.

use serde_json::Value as Json;

/// A value as the library database stores it: every field the commands
/// change is a SQLite `TEXT` or `INTEGER` column, or `NULL`. A flag is the
/// integer `1` or `0`, as SQLite keeps it, so what an agent reads from a
/// column it can write back unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Value {
    Null,
    Integer(i64),
    Text(String),
}

impl Value {
    pub(crate) fn from_json(json: &Json) -> Result<Self, String> {
        match json {
            Json::Null => Ok(Self::Null),
            Json::String(text) => Ok(Self::Text(text.clone())),
            Json::Number(number) => number
                .as_i64()
                .map(Self::Integer)
                .ok_or_else(|| "must be a whole number, as SQLite stores it".to_owned()),
            Json::Bool(_) => Err("a flag is 1 or 0, as SQLite stores it".to_owned()),
            Json::Array(_) | Json::Object(_) => {
                Err("must be text, a whole number or null".to_owned())
            }
        }
    }

    pub(crate) fn to_json(&self) -> Json {
        match self {
            Self::Null => Json::Null,
            Self::Integer(integer) => Json::from(*integer),
            Self::Text(text) => Json::from(text.as_str()),
        }
    }

    pub(crate) fn text(text: Option<&str>) -> Self {
        text.map_or(Self::Null, |text| Self::Text(text.to_owned()))
    }

    pub(crate) fn integer(integer: Option<i64>) -> Self {
        integer.map_or(Self::Null, Self::Integer)
    }

    pub(crate) fn flag(flag: bool) -> Self {
        Self::Integer(i64::from(flag))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::Value;

    #[test]
    fn values_are_what_sqlite_stores() {
        assert_eq!(Value::from_json(&json!(null)), Ok(Value::Null));
        assert_eq!(Value::from_json(&json!(12800)), Ok(Value::Integer(12800)));
        assert_eq!(
            Value::from_json(&json!("Am")),
            Ok(Value::Text("Am".to_owned()))
        );
        assert!(Value::from_json(&json!(true)).is_err(), "a flag is 1 or 0");
        assert!(Value::from_json(&json!(128.5)).is_err(), "no REAL column");
        assert!(Value::from_json(&json!(["a"])).is_err());
    }

    #[test]
    fn a_value_reads_back_as_written() {
        for value in [
            Value::Null,
            Value::Integer(-3),
            Value::Text("Drum & Bass".to_owned()),
        ] {
            assert_eq!(Value::from_json(&value.to_json()), Ok(value));
        }
    }
}
