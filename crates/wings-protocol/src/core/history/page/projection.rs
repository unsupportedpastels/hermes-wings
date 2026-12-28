//! Project only the large replay string at `messages[*].codex_reasoning_items`.
//! Keep one serde_json deserializer (and its validation and depth limit) throughout.
use super::http::LIMIT;
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

pub(super) fn decode(bytes: &[u8]) -> serde_json::Result<Value> {
    if bytes.len() as u64 <= LIMIT {
        return serde_json::from_slice(bytes);
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let value = Field::Page.deserialize(&mut de)?;
    de.end()?;
    Ok(value)
}

#[derive(Clone, Copy)]
enum Field {
    Page,
    Messages,
    Message,
    Replay,
}

impl<'de> DeserializeSeed<'de> for Field {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Field {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        if !matches!(self, Self::Page | Self::Message) {
            return Value::deserialize(MapAccessDeserializer::new(map));
        }
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.is_empty() && key.starts_with('$') {
                // Value can interpret a leading reserved key specially (e.g. raw JSON).
                return Value::deserialize(MapAccessDeserializer::new(WithFirst(Some(key), map)));
            }
            let value = match (self, key.as_str()) {
                (Self::Page, "messages") => map.next_value_seed(Self::Messages)?,
                (Self::Message, "codex_reasoning_items") => map.next_value_seed(Self::Replay)?,
                _ => map.next_value()?,
            };
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        if !matches!(self, Self::Messages) {
            return Value::deserialize(SeqAccessDeserializer::new(seq));
        }
        let mut rows = Vec::new();
        while let Some(row) = seq.next_element_seed(Self::Message)? {
            rows.push(row);
        }
        Ok(Value::Array(rows))
    }

    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        // Both borrowed and unescaped scratch strings have been validated. No
        // display field uses this provider state; null also replaces duplicates.
        if matches!(self, Self::Replay) && s.len() as u64 > LIMIT {
            Ok(Value::Null)
        } else {
            Ok(s.into())
        }
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
        Ok(b.into())
    }
    fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
        Ok(n.into())
    }
    fn visit_f64<E>(self, n: f64) -> Result<Value, E> {
        Ok(n.into())
    }
}

/// Give Value the first key back without reparsing the object or the page.
struct WithFirst<A>(Option<String>, A);

impl<'de, A: MapAccess<'de>> MapAccess<'de> for WithFirst<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        match self.0.take() {
            Some(key) => seed
                .deserialize(serde::de::value::StringDeserializer::new(key))
                .map(Some),
            None => self.1.next_key_seed(seed),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, A::Error> {
        self.1.next_value_seed(seed)
    }
}
