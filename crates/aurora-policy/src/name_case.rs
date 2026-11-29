//! Whether a condition's value is in the text of an object or array once the case of member
//! names stops counting.
//!
//! A condition compares such a value as text, with case, and many receivers match member names
//! without it: `{"Force":true}` is to them what a rule on `"force":true` names. The rule's value
//! is a fragment of text that need not say which of its parts are names (`orce":tr`), so it is
//! not taken apart. The body is: its text is read with [`fold`](crate::json::fold) for the
//! characters of a member name and literally for everything else, strings and numbers included.

use std::collections::HashMap;

use serde_json::Value;

use crate::json::{fold, fold_char};

/// One character of a value's text, and whether it belongs to a member name.
type Char = (char, bool);

/// How the members of an object are sorted. A name's case moves it among its siblings, so the
/// text is read both ways.
#[derive(Debug, Clone, Copy)]
enum Order {
    /// By the names as the body spells them: the order of the text compared with case.
    Spelled,
    /// By the names without case: the order of a body that spells them in lower case.
    Folded,
}

/// Compact JSON with every object's members sorted, as the compared text is.
fn write(v: &Value, order: Order, out: &mut Vec<Char>) {
    let mut push = |s: &str, name: bool| out.extend(s.chars().map(|c| (c, name)));
    match v {
        Value::Object(members) => {
            let mut members: Vec<(&String, &Value)> = members.iter().collect();
            match order {
                Order::Spelled => members.sort_by_key(|(k, _)| *k),
                Order::Folded => members.sort_by_cached_key(|(k, _)| fold(k).collect::<String>()),
            }
            push("{", false);
            for (i, (k, v)) in members.into_iter().enumerate() {
                if i > 0 {
                    out.push((',', false));
                }
                let name = Value::String(k.clone()).to_string();
                out.extend(name.chars().map(|c| (c, true)));
                out.push((':', false));
                write(v, order, out);
            }
            out.push(('}', false));
        }
        Value::Array(items) => {
            push("[", false);
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push((',', false));
                }
                write(v, order, out);
            }
            out.push((']', false));
        }
        scalar => push(&scalar.to_string(), false),
    }
}

fn same((c, name): Char, wanted: char) -> bool {
    if name {
        fold_char(c) == fold_char(wanted)
    } else {
        c == wanted
    }
}

/// A search for `wanted` anywhere in a text. The sender chooses the text, so the time taken
/// must not depend on how nearly it matches: every position of `wanted` is followed at once,
/// one bit each (shift-and).
struct Search {
    /// For a character read literally: the positions of `wanted` that hold it.
    literal: HashMap<char, Vec<u64>>,
    /// For a folded character of a name: the positions whose own folding is it.
    folded: HashMap<char, Vec<u64>>,
    len: usize,
}

impl Search {
    fn new(wanted: &[char]) -> Self {
        let words = wanted.len().div_ceil(64);
        let mut literal = HashMap::new();
        let mut folded = HashMap::new();
        for (i, &c) in wanted.iter().enumerate() {
            for (map, key) in [(&mut literal, c), (&mut folded, fold_char(c))] {
                let mask: &mut Vec<u64> = map.entry(key).or_insert_with(|| vec![0; words]);
                if let Some(word) = mask.get_mut(i / 64) {
                    *word |= 1 << (i % 64);
                }
            }
        }
        Self {
            literal,
            folded,
            len: wanted.len(),
        }
    }

    fn found_in(&self, text: &[Char]) -> bool {
        let Some(last) = self.len.checked_sub(1) else {
            return true;
        };
        // Bit `i`: the text read so far ends with the first `i + 1` characters of `wanted`.
        let mut state = vec![0_u64; self.len.div_ceil(64)];
        text.iter().any(|&(c, name)| {
            let mask = if name {
                self.folded.get(&fold_char(c))
            } else {
                self.literal.get(&c)
            };
            let Some(mask) = mask else {
                state.fill(0);
                return false;
            };
            let mut carry = 1;
            for (word, mask) in state.iter_mut().zip(mask) {
                let out = *word >> 63;
                *word = ((*word << 1) | carry) & mask;
                carry = out;
            }
            state
                .get(last / 64)
                .is_some_and(|w| w & (1 << (last % 64)) != 0)
        })
    }
}

/// Whether `v`'s text, member names read without case, contains `wanted` (`whole`: is it).
pub(crate) fn matches(v: &Value, wanted: &str, whole: bool) -> bool {
    let wanted: Vec<char> = wanted.chars().collect();
    let search = (!whole).then(|| Search::new(&wanted));
    [Order::Spelled, Order::Folded].into_iter().any(|order| {
        let mut text = Vec::new();
        write(v, order, &mut text);
        match &search {
            Some(search) => search.found_in(&text),
            None => {
                text.len() == wanted.len() && text.iter().zip(&wanted).all(|(&c, &w)| same(c, w))
            }
        }
    })
}
