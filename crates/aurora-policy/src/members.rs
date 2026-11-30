//! A condition's value read as the members of an object.
//!
//! A value that names several members is found in an object's text only while they stand next
//! to each other, in the order the value writes them: a sender puts another member between
//! them. So where the text misses, a value that reads as whole members is also looked up member
//! by member. That reading never decides a condition. It only says that a miss of the text is
//! not certain.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::json::{self, Node, fold};

/// `value` as whole members of one object, with braces or without, and whether it has them.
/// `None` when it is not that, or two of its names are one name without case.
fn parse(value: &str) -> Option<(Map<String, Value>, bool)> {
    let (node, braced) = match json::parse(value.as_bytes()) {
        Some(node @ Node::Object(_)) => (node, true),
        _ => (json::parse(format!("{{{value}}}").as_bytes())?, false),
    };
    if node.has_colliding_names() {
        return None;
    }
    match node.value() {
        Ok(Value::Object(members)) => Some((members, braced)),
        _ => None,
    }
}

/// The members a value is looked up by: those of a braced object, or two or more without
/// braces. One member without braces is a piece of text like any other.
fn read(value: &str) -> Option<Map<String, Value>> {
    let (members, braced) = parse(value)?;
    (members.len() >= if braced { 1 } else { 2 }).then_some(members)
}

/// The same JSON value, member names read without case.
fn same(value: &Value, wanted: &Value) -> bool {
    match (value, wanted) {
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && holds(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        // `3.0` and `3` are one number; two integers compare exactly.
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            a.as_f64() == b.as_f64()
        }
        _ => value == wanted,
    }
}

/// Whether `object` holds every member of `wanted`. `object` must have no two names that are
/// one without case. The sender chooses its size, so it is read once.
fn holds(object: &Map<String, Value>, wanted: &Map<String, Value>) -> bool {
    let by_name: HashMap<String, &Value> = object
        .iter()
        .map(|(name, v)| (fold(name).collect(), v))
        .collect();
    wanted.iter().all(|(name, wanted)| {
        by_name
            .get(&fold(name).collect::<String>())
            .is_some_and(|v| same(v, wanted))
    })
}

/// Whether `v` is an object that holds the members `wanted` names, at any position
/// (`whole`: exactly those).
pub(crate) fn matches(v: &Value, wanted: &str, whole: bool) -> bool {
    let (Value::Object(object), Some(wanted)) = (v, read(wanted)) else {
        return false;
    };
    (!whole || object.len() == wanted.len()) && holds(object, &wanted)
}

/// Whether `value` seems to name several fields and does not read as whole ones (one cut in
/// the middle of a member, say), so only its text is ever compared. For a hint to its author:
/// it decides no request.
#[must_use]
pub fn unreadable_fields(value: &str) -> bool {
    if parse(value).is_some() {
        return false;
    }
    let text = value.trim_start();
    let text = text.strip_prefix('{').unwrap_or(text);
    let (mut names, mut next_string) = (0_u32, false);
    let (mut depth, mut backslashes) = (0_i32, 0_u32);
    for (i, c) in text.char_indices() {
        let after = || text.get(i + 1..).unwrap_or_default().trim_start();
        match c {
            // A quote that closes a name.
            '"' if backslashes % 2 == 0 && after().starts_with(':') => names += 1,
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            // Something quoted follows outside any object or array of the value's own.
            ',' if depth <= 0 && after().starts_with('"') => next_string = true,
            _ => {}
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
    }
    names > 1 || (names == 1 && next_string)
}
