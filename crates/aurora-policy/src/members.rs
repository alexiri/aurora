//! A condition's value read as the members of an object.
//!
//! A value that names several members is found in a text only while they stand next to each
//! other, in the order the value writes them: a sender puts another member between them. So
//! where the text misses, a value that reads as whole members is also looked up member by
//! member in the objects compared. That reading never decides a condition. It only says that a
//! miss of the text is not certain.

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
fn looked_up(value: &str) -> Option<Map<String, Value>> {
    let (members, braced) = parse(value)?;
    (members.len() >= if braced { 1 } else { 2 }).then_some(members)
}

/// A value with every object indexed by its members' names without case. It is built once,
/// however often an object is then looked in: the sender chooses how large the compared value
/// is. No object in it may have two names that are one without case.
enum Indexed<'a> {
    Scalar(&'a Value),
    Array(Vec<Indexed<'a>>),
    Object(Members<'a>),
}

type Members<'a> = HashMap<String, Indexed<'a>>;

fn index(v: &Value) -> Indexed<'_> {
    match v {
        Value::Object(members) => Indexed::Object(index_members(members)),
        Value::Array(items) => Indexed::Array(items.iter().map(index).collect()),
        scalar => Indexed::Scalar(scalar),
    }
}

fn index_members(members: &Map<String, Value>) -> Members<'_> {
    members
        .iter()
        .map(|(name, v)| (fold(name).collect(), index(v)))
        .collect()
}

/// Whether `value` is the JSON value `wanted`. With `exact` unset, an object in it may have
/// more members than the one wanted; an array has the same elements in order either way.
fn same(value: &Indexed, wanted: &Indexed, exact: bool) -> bool {
    match (value, wanted) {
        (Indexed::Object(a), Indexed::Object(b)) => {
            (!exact || a.len() == b.len()) && holds(a, b, exact)
        }
        (Indexed::Array(a), Indexed::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b, exact))
        }
        // `3.0` and `3` are one number; two integers compare exactly.
        (Indexed::Scalar(Value::Number(a)), Indexed::Scalar(Value::Number(b)))
            if a.is_f64() || b.is_f64() =>
        {
            a.as_f64() == b.as_f64()
        }
        (Indexed::Scalar(a), Indexed::Scalar(b)) => a == b,
        _ => false,
    }
}

/// Whether `object` holds every member of `wanted`. It stops at the first it does not, so it
/// takes no more look-ups than `object` has members, and one.
fn holds(object: &Members, wanted: &Members, exact: bool) -> bool {
    wanted.iter().all(|(name, wanted)| {
        object
            .get(name)
            .is_some_and(|value| same(value, wanted, exact))
    })
}

/// Whether some object in `value`, at any depth, holds `wanted`.
fn within(value: &Indexed, wanted: &Members) -> bool {
    match value {
        Indexed::Object(object) => {
            holds(object, wanted, false) || object.values().any(|v| within(v, wanted))
        }
        Indexed::Array(items) => items.iter().any(|v| within(v, wanted)),
        Indexed::Scalar(_) => false,
    }
}

/// Whether the members `wanted` names are in an object somewhere in `v`, at any position among
/// others (`whole`: whether `v` itself is an object of exactly those, at every depth).
pub(crate) fn matches(v: &Value, wanted: &str, whole: bool) -> bool {
    if !matches!(v, Value::Object(_) | Value::Array(_)) {
        return false;
    }
    let Some(wanted) = looked_up(wanted) else {
        return false;
    };
    let (value, wanted) = (index(v), index_members(&wanted));
    if whole {
        matches!(&value, Indexed::Object(o) if o.len() == wanted.len() && holds(o, &wanted, true))
    } else {
        within(&value, &wanted)
    }
}

/// Whether `value` reads as one or more whole members of an object. For a hint to its author:
/// it decides no request.
#[must_use]
pub fn whole_members(value: &str) -> bool {
    parse(value).is_some_and(|(members, _)| !members.is_empty())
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
