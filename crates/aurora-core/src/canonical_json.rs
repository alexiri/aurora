//! (D-530) **The one way to hash, sign or compare JSON.** `serde_json` keeps an object's members
//! in the order they were written (`preserve_order`, on for the whole workspace), so the same
//! object can be written in many ways. Whatever turns JSON into bytes that are hashed, signed,
//! stored to be compared, or used as an `ETag` writes them here, never with `to_vec` or
//! `to_string`: compact, with every object's keys sorted and every array's order kept.
//!
//! Strings and numbers are written by `serde_json` itself, so the bytes are the ones a sorted
//! `to_vec` writes: digests made before `preserve_order` keep their values.

use serde_json::Value;

fn write(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.extend(Value::String(k.clone()).to_string().bytes());
                out.push(b':');
                write(&m[k], out);
            }
            out.push(b'}');
        }
        Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(x, out);
            }
            out.push(b']');
        }
        other => out.extend(other.to_string().bytes()),
    }
}

/// Compact JSON with sorted object keys.
#[must_use]
pub fn to_bytes(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(v, &mut out);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_same_object_in_two_key_orders_has_one_writing_with_sorted_keys() {
        let parse = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        let one = parse(r#"{"b":[{"z":null,"A":-1.5e3}],"a":"é\n\"","é":18446744073709551615}"#);
        let two = parse(r#"{"é":18446744073709551615,"a":"é\n\"","b":[{"A":-1.5e3,"z":null}]}"#);
        // Keys by their bytes, as a sorted map has them.
        let want = r#"{"a":"é\n\"","b":[{"A":-1500.0,"z":null}],"é":18446744073709551615}"#;
        assert_eq!(String::from_utf8(to_bytes(&one)).unwrap(), want);
        assert_eq!(to_bytes(&two), to_bytes(&one));
    }

    /// Arrays are not sorted: their order means something.
    #[test]
    fn arrays_keep_their_order() {
        assert_eq!(to_bytes(&serde_json::json!([2, 1])), b"[2,1]");
    }
}
