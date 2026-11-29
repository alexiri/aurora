//! (P6-MIX-2, C-1212) The one edit the router makes to a request: the top-level `model`. The body is
//! never written again as JSON; the bytes of that one string are replaced, so everything else stays
//! as the harness sent it.

use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// The members of a JSON object in order, repeats included, each value as its own bytes.
pub(super) struct Members<'a>(pub(super) Vec<(Cow<'a, str>, &'a RawValue)>);

#[derive(serde::Deserialize)]
struct Key<'a>(#[serde(borrow)] Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for Members<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Members<'a>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(Key(k)) = map.next_key()? {
                    out.push((k, map.next_value::<&'a RawValue>()?));
                }
                Ok(Members(out))
            }
        }
        d.deserialize_map(V(std::marker::PhantomData))
    }
}

/// Where `part`, borrowed from `whole`, lies in it.
pub(super) fn span_in(whole: &[u8], part: &str) -> Range<usize> {
    let start = part.as_ptr() as usize - whole.as_ptr() as usize;
    start..start + part.len()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// The one top-level string `model`: its value and the bytes of the JSON string.
    Model { value: String, span: Range<usize> },
    /// No JSON object, no `model`, or one that is no string.
    Nothing,
    /// Two `model` members: which one the AI service would read is not the router's to guess.
    Duplicate,
}

pub fn find_model(body: &[u8]) -> Found {
    let Ok(Members(members)) = serde_json::from_slice::<Members<'_>>(body) else {
        return Found::Nothing;
    };
    let mut models = members.iter().filter(|(k, _)| k == "model");
    let Some((_, raw)) = models.next() else {
        return Found::Nothing;
    };
    if models.next().is_some() {
        return Found::Duplicate;
    }
    match serde_json::from_str::<String>(raw.get()) {
        Ok(value) => Found::Model {
            value,
            span: span_in(body, raw.get()),
        },
        Err(_) => Found::Nothing,
    }
}

/// `body` with the bytes at `span` replaced by the JSON string of `value`.
pub fn replace(body: &[u8], span: Range<usize>, value: &str) -> Vec<u8> {
    let new = serde_json::Value::String(value.to_owned()).to_string();
    let mut out = Vec::with_capacity(body.len() - span.len() + new.len());
    out.extend_from_slice(&body[..span.start]);
    out.extend_from_slice(new.as_bytes());
    out.extend_from_slice(&body[span.end..]);
    out
}
