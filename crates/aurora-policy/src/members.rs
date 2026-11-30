//! A condition's value read as JSON, where its text is not found.
//!
//! A text is found only as the value writes it, and the sender chooses how to write: another
//! member between the named ones, another element in a named array, `"true"` or `1` for `true`,
//! which many receivers read as the same. So where the text misses, a value that reads as whole
//! members or as an array is also looked up in the objects and arrays compared, and a scalar is
//! also compared as such a receiver reads it. That reading never decides a condition. It only
//! says that a miss of the text is not certain.

use std::collections::HashMap;

use serde_json::{Map, Number, Value};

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

/// What a value is looked up as in an object or array: an array with elements; the members of
/// a braced object, or two or more without braces; or one member without braces. Under
/// `equals` (`whole`) one such member counts only when its value is an object: no other is ever
/// the text of an object, so there is no match to get past.
fn looked_up(value: &str, whole: bool) -> Option<Value> {
    if let Some(array @ Node::Array(_)) = json::parse(value.as_bytes()) {
        if array.has_colliding_names() {
            return None;
        }
        // Every array has all the elements of an empty one.
        return array
            .value()
            .ok()
            .filter(|v| v.as_array().is_some_and(|items| !items.is_empty()));
    }
    let (members, braced) = parse(value)?;
    let by_member = match members.len() {
        0 => false,
        1 => braced || !whole || members.values().any(Value::is_object),
        _ => true,
    };
    by_member.then_some(Value::Object(members))
}

/// A value with every object indexed by its members' names without case. It is built once,
/// however often an object is then looked in: the sender chooses how large the compared value
/// is. No object in it may have two names that are one without case.
enum Indexed<'a> {
    Scalar(Scalar<'a>),
    Array(Vec<Indexed<'a>>),
    Object(Members<'a>),
}

type Members<'a> = HashMap<String, Indexed<'a>>;

/// A scalar, with the number a string is written as. It is read once: one element can be
/// compared with many.
struct Scalar<'a> {
    value: &'a Value,
    numeral: Option<Number>,
}

impl<'a> Scalar<'a> {
    fn new(value: &'a Value) -> Self {
        let numeral = value.as_str().and_then(numeral);
        Self { value, numeral }
    }
}

/// The number `s` is, written as JSON writes numbers and with nothing around it: not `05`,
/// `+5` or ` 5`.
fn numeral(s: &str) -> Option<Number> {
    (s.starts_with(|c: char| c == '-' || c.is_ascii_digit())
        && s.ends_with(|c: char| c.is_ascii_digit()))
    .then(|| serde_json::from_str(s).ok())
    .flatten()
}

/// `3.0` and `3` are one number; two integers compare exactly.
fn same_number(a: &Number, b: &Number) -> bool {
    if a.is_f64() || b.is_f64() {
        a.as_f64() == b.as_f64()
    } else {
        a == b
    }
}

/// The boolean a receiver that coerces types reads `v` as: `"true"`, `"1"` and `1` are true,
/// `"false"`, `"0"` and `0` false, and nothing else is either.
fn as_boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        Value::Number(n) => match n.as_f64() {
            Some(1.0) => Some(true),
            Some(0.0) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Whether two scalars are one value, or one to a receiver that coerces types: a boolean and
/// what [`as_boolean`] reads as it, a number and a string that writes it, `null` and `""`.
/// This is the whole list. Two strings are never coerced to each other.
fn same_scalar(a: &Scalar, b: &Scalar) -> bool {
    match (a.value, b.value) {
        (Value::Number(x), Value::Number(y)) => same_number(x, y),
        (Value::Number(x), Value::String(_)) => {
            b.numeral.as_ref().is_some_and(|y| same_number(x, y))
        }
        (Value::String(_), Value::Number(y)) => {
            a.numeral.as_ref().is_some_and(|x| same_number(x, y))
        }
        (Value::Bool(x), other) | (other, Value::Bool(x)) => as_boolean(other) == Some(*x),
        (Value::Null, Value::String(s)) | (Value::String(s), Value::Null) => s.is_empty(),
        (x, y) => x == y,
    }
}

fn index(v: &Value) -> Indexed<'_> {
    match v {
        Value::Object(members) => Indexed::Object(index_members(members)),
        Value::Array(items) => Indexed::Array(items.iter().map(index).collect()),
        scalar => Indexed::Scalar(Scalar::new(scalar)),
    }
}

fn index_members(members: &Map<String, Value>) -> Members<'_> {
    members
        .iter()
        .map(|(name, v)| (fold(name).collect(), index(v)))
        .collect()
}

/// Whether `value` is the JSON value `wanted`, scalars as [`same_scalar`] reads them. With
/// `exact` unset, an object in it may have more members than the one wanted, and an array need
/// only have every element the wanted one lists, wherever it is (an empty one: is empty). With
/// it set, an array has the same elements in the same order.
fn same(value: &Indexed, wanted: &Indexed, exact: bool) -> bool {
    match (value, wanted) {
        (Indexed::Object(a), Indexed::Object(b)) => {
            (!exact || a.len() == b.len()) && holds(a, b, exact)
        }
        (Indexed::Array(a), Indexed::Array(b)) => {
            if exact || b.is_empty() {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b, exact))
            } else {
                b.iter()
                    .all(|wanted| a.iter().any(|value| same(value, wanted, false)))
            }
        }
        (Indexed::Scalar(a), Indexed::Scalar(b)) => same_scalar(a, b),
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

/// Whether some object or array in `value`, at any depth, holds `wanted`, which is one or
/// the other.
fn within(value: &Indexed, wanted: &Indexed) -> bool {
    same(value, wanted, false)
        || match value {
            Indexed::Object(object) => object.values().any(|v| within(v, wanted)),
            Indexed::Array(items) => items.iter().any(|v| within(v, wanted)),
            Indexed::Scalar(_) => false,
        }
}

/// Whether the scalar `v` is the one `wanted` writes, as [`same_scalar`] reads them. An empty
/// value writes the empty string.
fn scalar_matches(v: &Value, wanted: &str) -> bool {
    let wanted = match json::parse(wanted.as_bytes()) {
        Some(Node::Scalar(wanted)) => wanted,
        _ if wanted.is_empty() => Value::String(String::new()),
        _ => return false,
    };
    same_scalar(&Scalar::new(v), &Scalar::new(&wanted))
}

/// Whether `v` has what `wanted` names. A scalar: is it that value. An object or array:
/// whether the members or elements named are in an object or array somewhere in it, at any
/// position among others (`whole`: whether `v` itself is exactly that, at every depth).
pub(crate) fn matches(v: &Value, wanted: &str, whole: bool) -> bool {
    if !matches!(v, Value::Object(_) | Value::Array(_)) {
        return scalar_matches(v, wanted);
    }
    let Some(wanted) = looked_up(wanted, whole) else {
        return false;
    };
    let (value, wanted) = (index(v), index(&wanted));
    if whole {
        same(&value, &wanted, true)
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
    // Read as members, or as an array, which is looked up by its elements.
    if parse(value).is_some() || looked_up(value, false).is_some() {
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
