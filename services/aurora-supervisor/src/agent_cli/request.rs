//! (P5-GUIDE-6, `docs/24 §10a` *App targets*, SEC-118) Building one request from an operation and
//! the agent's arguments: coercion to the declared types, validation before anything is sent, and
//! path building where a value is always **one percent-encoded segment** (it can never add a
//! segment, `..`, `?` or `#`). Everything here is help, never enforcement: the gateway decides.
use serde_json::{Map, Value};

use super::api::{Body, Operation, Param};
use super::text::{oneline, pct};

/// One `name=value` or `name:=<json>` argument.
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    Plain(String, String),
    Raw(String, Value),
}

impl Arg {
    fn name(&self) -> &str {
        match self {
            Self::Plain(n, _) | Self::Raw(n, _) => n,
        }
    }
}

/// What the help and `describe` say about the `@` forms.
pub const FILE_ARGS_HELP: &str = "name=@file sends a file's text as the value and name:=@file.json \
     its JSON; write name=\\@… for text that starts with @";

/// Splits the arguments and reads the files they name (FIX-330): `name=@path` is the file's text,
/// `name:=@path` its JSON, `name=\@…` the text `@…`. A value that starts with `@` is never sent as
/// written. Each file, and all the values together, are at most `cap` bytes.
pub fn parse_args(items: &[String], cap: usize) -> Result<Vec<Arg>, String> {
    parse_args_with(items, cap, read_file)
}

/// The same rules as `--body @file`: whatever the process may open, read up to `limit` bytes.
fn read_file(path: &str, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)?
        .take(limit)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

/// A size cap as the messages say it.
fn size(bytes: usize) -> String {
    const MIB: usize = 1024 * 1024;
    if bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} bytes")
    }
}

/// `s` quoted for a message, cut when long (a value or path may be a whole file).
pub(super) fn quoted(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return format!("{s:?}");
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    format!("{t:?}")
}

/// The UTF-8 content of the file `name` names, at most `cap` bytes.
fn file_text(
    name: &str,
    path: &str,
    cap: usize,
    read: &impl Fn(&str, u64) -> std::io::Result<Vec<u8>>,
) -> Result<String, String> {
    let literal = format!("To send text that starts with @, write {name}=\\@… or {name}:='\"@…\"'");
    if path.is_empty() {
        return Err(format!("argument {name}: no file path after @. {literal}"));
    }
    let shown = quoted(path, 300);
    let bytes = read(path, cap as u64 + 1).map_err(|e| {
        let why = e.to_string();
        let why = why.split(" (os error").next().unwrap_or_default();
        format!("argument {name}: cannot read file {shown}: {why}. {literal}")
    })?;
    if bytes.len() > cap {
        return Err(format!(
            "argument {name}: file {shown} is over {}; nothing was sent",
            size(cap)
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        format!(
            "argument {name}: file {shown} is not UTF-8 text; use --body @file, or an \
             operation that takes binary"
        )
    })
}

/// One trailing newline off, like `$(cat file)` takes the last line's end (but only one).
fn without_final_newline(mut s: String) -> String {
    if s.ends_with('\n') {
        s.pop();
        if s.ends_with('\r') {
            s.pop();
        }
    }
    s
}

fn parse_args_with(
    items: &[String],
    cap: usize,
    read: impl Fn(&str, u64) -> std::io::Result<Vec<u8>>,
) -> Result<Vec<Arg>, String> {
    let mut total = 0usize;
    let mut out = Vec::with_capacity(items.len());
    for s in items {
        let Some(eq) = s.find('=') else {
            return Err(format!(
                "argument {s:?}: expected name=value or name:=<json>"
            ));
        };
        let (head, value) = (&s[..eq], &s[eq + 1..]);
        let (name, json) = match head.strip_suffix(':') {
            Some(name) => (name, true),
            None => (head, false),
        };
        if name.is_empty() {
            return Err(format!("argument {s:?}: empty name"));
        }
        let (arg, len) = if let Some(path) = value.strip_prefix('@') {
            let text = file_text(name, path, cap, &read)?;
            let len = text.len();
            let arg = if json {
                let v = serde_json::from_str(&text).map_err(|e| {
                    format!(
                        "argument {name}:=@…: file {}: not valid JSON: {e}",
                        quoted(path, 300)
                    )
                })?;
                Arg::Raw(name.to_owned(), v)
            } else {
                Arg::Plain(name.to_owned(), without_final_newline(text))
            };
            (arg, len)
        } else if json {
            let v = serde_json::from_str(value)
                .map_err(|e| format!("argument {name}:=…: not valid JSON: {e}"))?;
            (Arg::Raw(name.to_owned(), v), value.len())
        } else {
            // Only a leading `\@` is special.
            let text = if value.starts_with("\\@") {
                &value[1..]
            } else {
                value
            };
            (Arg::Plain(name.to_owned(), text.to_owned()), text.len())
        };
        total = total.saturating_add(len);
        if total > cap {
            return Err(format!(
                "argument {name}: the arguments together are over {}; nothing was sent",
                size(cap)
            ));
        }
        out.push(arg);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuiltBody {
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Built {
    pub method: String,
    /// Starts with `/`, every segment already encoded.
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Option<BuiltBody>,
}

/// Headers an operation may never set, whatever its file says (defence in depth: the linter
/// refuses them at ingest, SEC-118).
fn header_forbidden(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
    ) || (n.starts_with("x-aurora-")
        // Neither is a credential: a dry run sends nothing, and the context header only says
        // where to look for what the request names (the gateway checks it and never forwards it).
        && !matches!(n.as_str(), "x-aurora-dry-run" | "x-aurora-context"))
        || n.starts_with("proxy-")
}

fn scalar_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn coerce_one(name: &str, ty: &str, raw: &str) -> Result<Value, String> {
    match ty {
        "integer" => raw
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| format!("{name}: {} is not an integer", quoted(raw, 120))),
        "number" => raw
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .and_then(|f| {
                if raw.contains(['.', 'e', 'E']) {
                    serde_json::Number::from_f64(f).map(Value::Number)
                } else {
                    raw.parse::<i64>().ok().map(Value::from)
                }
            })
            .ok_or_else(|| format!("{name}: {} is not a number", quoted(raw, 120))),
        "boolean" => match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(format!("{name}: {} is not true or false", quoted(raw, 120))),
        },
        _ => Ok(Value::String(raw.to_owned())),
    }
}

/// A `name:=<json>` value must be the JSON kind the field declares (`null` is left to the
/// gateway and the API; `json` and any type not listed take anything). The message is one line
/// and shows the right form.
fn kind_matches(p: &Param, v: &Value) -> Result<(), String> {
    let (ok, article) = match p.ty.as_str() {
        // The operations file has no object type, so a field that holds an object (a dashboard, a
        // set of labels) is declared `string` and given as `name:=<json>`: an object passes.
        "string" => (v.is_string() || v.is_object(), "a string"),
        "integer" => (v.is_i64() || v.is_u64(), "an integer"),
        "number" => (v.is_number(), "a number"),
        "boolean" => (v.is_boolean(), "a boolean"),
        "array" => (v.is_array(), "an array"),
        "object" => (v.is_object(), "an object"),
        _ => return Ok(()),
    };
    if ok || v.is_null() {
        return Ok(());
    }
    let name = &p.name;
    let about = p
        .description
        .as_deref()
        .map(|d| oneline(d, 80))
        .filter(|d| !d.is_empty())
        .map_or_else(String::new, |d| format!(" ({d})"));
    let form = match p.ty.as_str() {
        "string" => {
            let text = match v {
                Value::Array(a)
                    if !a.is_empty() && a.iter().all(|x| !x.is_array() && !x.is_object()) =>
                {
                    a.iter().map(scalar_string).collect::<Vec<_>>().join(",")
                }
                Value::Number(_) | Value::Bool(_) => scalar_string(v),
                _ => "<text>".to_owned(),
            };
            format!("pass {name}={text}, not {name}:=[...]")
        }
        "integer" | "number" | "boolean" => {
            format!(
                "pass {name}=<{}> or {name}:=<{}>, not another kind",
                p.ty, p.ty
            )
        }
        _ => format!("pass {name}:=<{}>", p.ty),
    };
    Err(format!("{name} is {article} here{about}: {form}"))
}

/// The value of one declared parameter or body field from the arguments: `None` when absent and
/// without a default. Arrays take repeated names; every other type takes exactly one.
fn value_for(p: &Param, args: &[Arg], allow_raw: bool) -> Result<Option<Value>, String> {
    let mut plain: Vec<&str> = Vec::new();
    let mut raw: Option<&Value> = None;
    for a in args.iter().filter(|a| a.name() == p.name) {
        match a {
            // (C-911) A `json` field is structured: only `name:=<json>` carries it.
            Arg::Plain(..) if p.ty == "json" => {
                return Err(format!(
                    "{0}: this field is JSON; pass it as {0}:=<json> (for example {0}:='\"text\"' or {0}:='{{\"a\":1}}')",
                    p.name
                ));
            }
            Arg::Plain(_, v) => plain.push(v),
            Arg::Raw(_, v) => {
                if !allow_raw {
                    return Err(format!(
                        "{}: name:=<json> is for body fields; use {}=<value>",
                        p.name, p.name
                    ));
                }
                if raw.replace(v).is_some() {
                    return Err(format!("{} given twice", p.name));
                }
            }
        }
    }
    if raw.is_some() && !plain.is_empty() {
        return Err(format!("{} given twice", p.name));
    }
    let value = if let Some(v) = raw {
        kind_matches(p, v)?;
        Some(v.clone())
    } else if p.ty == "array" {
        if plain.is_empty() {
            None
        } else {
            Some(Value::Array(
                plain
                    .iter()
                    .map(|s| Value::String((*s).to_owned()))
                    .collect(),
            ))
        }
    } else {
        match plain.as_slice() {
            [] => None,
            [one] => Some(coerce_one(&p.name, &p.ty, one)?),
            _ => return Err(format!("{} given more than once", p.name)),
        }
    };
    let value = match value {
        None if p.is_required() => p.default.clone(),
        other => other,
    };
    if let (Some(v), Some(allowed)) = (&value, &p.values) {
        let items: Vec<&Value> = match v {
            Value::Array(a) => a.iter().collect(),
            one => vec![one],
        };
        for item in items {
            if !allowed
                .iter()
                .any(|a| scalar_string(a) == scalar_string(item))
            {
                let list: Vec<String> = allowed.iter().map(scalar_string).collect();
                return Err(format!(
                    "{}: {} is not one of {}",
                    p.name,
                    oneline(&scalar_string(item), 120),
                    list.join(", ")
                ));
            }
        }
    }
    if value.is_none() && p.is_required() {
        return Err(format!("missing required {} ({})", p.name, p.ty));
    }
    Ok(value)
}

fn as_pairs(name: &str, v: &Value) -> Result<Vec<(String, String)>, String> {
    match v {
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Array(_) | Value::Object(_) => Err(format!(
                    "{name}: nested values cannot go in a query or form"
                )),
                s => Ok((name.to_owned(), scalar_string(s))),
            })
            .collect(),
        Value::Object(_) => Err(format!("{name}: an object cannot go in a query or form")),
        Value::Null => Ok(Vec::new()),
        s => Ok(vec![(name.to_owned(), scalar_string(s))]),
    }
}

fn no_unknown(declared: &[&str], args: &[Arg], what: &str) -> Result<(), String> {
    for a in args {
        if !declared.contains(&a.name()) {
            let known = if declared.is_empty() {
                "none".to_owned()
            } else {
                declared.join(", ")
            };
            return Err(format!("unknown {what} {:?} (known: {known})", a.name()));
        }
    }
    Ok(())
}

/// A path template with every `{name}` segment replaced by the percent-encoded value.
fn fill_path(template: &str, params: &[(&str, String)]) -> Result<String, String> {
    let mut out = String::new();
    for seg in template.split('/').skip(1) {
        out.push('/');
        if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            let Some((_, v)) = params.iter().find(|(n, _)| *n == name) else {
                return Err(format!("missing path parameter {name}"));
            };
            if v.is_empty() || v == "." || v == ".." {
                return Err(format!("{name}: {v:?} is not a usable path segment"));
            }
            out.push_str(&pct(v));
        } else {
            out.push_str(seg);
        }
    }
    Ok(if out.is_empty() { "/".to_owned() } else { out })
}

fn encode_body(b: &Body, args: &[Arg]) -> Result<Option<BuiltBody>, String> {
    let mut fields = Map::new();
    for f in &b.fields {
        if let Some(v) = value_for(f, args, true)? {
            fields.insert(f.name.clone(), v);
        }
    }
    let ct = b.content_type.as_str();
    // A JSON body with no field given is `{}`, not no body: a route that takes only that JSON
    // object (and reads no body as "not that object") accepts it, and the API reads it as all
    // defaults. A form body with no field stays empty.
    if fields.is_empty() && ct != "application/json" {
        return Ok(None);
    }
    match ct {
        "application/json" => Ok(Some(BuiltBody {
            content_type: ct.to_owned(),
            bytes: serde_json::to_vec(&Value::Object(fields)).map_err(|e| e.to_string())?,
        })),
        "application/x-www-form-urlencoded" => {
            let mut pairs = Vec::new();
            for (k, v) in &fields {
                pairs.extend(as_pairs(k, v)?);
            }
            Ok(Some(BuiltBody {
                content_type: ct.to_owned(),
                bytes: pairs
                    .iter()
                    .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
                    .collect::<Vec<_>>()
                    .join("&")
                    .into_bytes(),
            }))
        }
        other => Err(format!(
            "{other} bodies are not built by aurora-agent; use --body @file with a prepared body"
        )),
    }
}

/// Builds the request of a package operation. `whole_body` (from `--body`) replaces the field
/// arguments: then `name=value` covers parameters only.
pub fn build_operation(
    op: &Operation,
    args: &[Arg],
    whole_body: Option<Vec<u8>>,
) -> Result<Built, String> {
    let mut declared: Vec<&str> = op.params.iter().map(|p| p.name.as_str()).collect();
    if whole_body.is_none()
        && let Some(b) = &op.body
    {
        declared.extend(b.fields.iter().map(|f| f.name.as_str()));
    }
    no_unknown(&declared, args, "argument")?;
    let mut path_values: Vec<(&str, String)> = Vec::new();
    let mut query = Vec::new();
    let mut headers = Vec::new();
    for p in &op.params {
        let Some(v) = value_for(p, args, false)? else {
            continue;
        };
        match p.location.as_deref() {
            Some("path") => path_values.push((p.name.as_str(), scalar_string(&v))),
            Some("query") => query.extend(as_pairs(&p.name, &v)?),
            Some("header") => {
                if header_forbidden(&p.name) {
                    return Err(format!("header {} cannot be set from here", p.name));
                }
                headers.push((p.name.clone(), scalar_string(&v)));
            }
            other => return Err(format!("{}: unknown parameter location {other:?}", p.name)),
        }
    }
    let path = fill_path(&op.path, &path_values)?;
    let body = match whole_body {
        Some(bytes) => Some(BuiltBody {
            content_type: op
                .body
                .as_ref()
                .map_or("application/json", |b| b.content_type.as_str())
                .to_owned(),
            bytes,
        }),
        None => match &op.body {
            Some(b) => encode_body(b, args)?,
            None => None,
        },
    };
    Ok(Built {
        method: op.method.to_ascii_uppercase(),
        path,
        query,
        headers,
        body,
    })
}

/// `--path` is sent to the account's host only: a path, never a URL, never a query string.
pub fn validate_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err("--path must start with a single /".into());
    }
    let b = path.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let ok = c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            );
        if c == b'%' {
            if i + 2 >= b.len() || !(b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit()) {
                return Err("--path: % must be followed by two hex digits".into());
            }
            i += 3;
            continue;
        }
        if !ok {
            return Err(format!(
                "--path: character {:?} is not allowed (no query string, fragment, space or backslash; percent-encode it)",
                char::from(c)
            ));
        }
        i += 1;
    }
    for seg in path.split('/').skip(1) {
        let l = seg.to_ascii_lowercase();
        if matches!(l.as_str(), "." | ".." | "%2e" | "%2e%2e" | ".%2e" | "%2e.") {
            return Err("--path: a . or .. segment is not allowed".into());
        }
    }
    Ok(())
}

/// A request to an arbitrary path (a catalogue entry or anything not listed): `name=value` are
/// query parameters, `name:=<json>` are JSON body fields, `--body` is the whole body.
pub fn build_adhoc(
    path: &str,
    method: &str,
    args: &[Arg],
    whole_body: Option<Vec<u8>>,
) -> Result<Built, String> {
    validate_path(path)?;
    let mut query = Vec::new();
    let mut fields = Map::new();
    for a in args {
        match a {
            Arg::Plain(n, v) => query.push((n.clone(), v.clone())),
            Arg::Raw(n, v) => {
                fields.insert(n.clone(), v.clone());
            }
        }
    }
    if whole_body.is_some() && !fields.is_empty() {
        return Err("name:=<json> cannot be combined with --body".into());
    }
    let body = match whole_body {
        Some(bytes) => Some(BuiltBody {
            content_type: "application/json".into(),
            bytes,
        }),
        None if fields.is_empty() => None,
        None => Some(BuiltBody {
            content_type: "application/json".into(),
            bytes: serde_json::to_vec(&Value::Object(fields)).map_err(|e| e.to_string())?,
        }),
    };
    Ok(Built {
        method: method.to_ascii_uppercase(),
        path: path.to_owned(),
        query,
        headers: Vec::new(),
        body,
    })
}

/// `?a=1&b=2` (empty string without parameters), names and values percent-encoded.
#[must_use]
pub fn query_string(query: &[(String, String)]) -> String {
    if query.is_empty() {
        return String::new();
    }
    format!(
        "?{}",
        query
            .iter()
            .map(|(k, v)| format!("{}={}", pct(k), pct(v)))
            .collect::<Vec<_>>()
            .join("&")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(json: &str) -> Operation {
        serde_json::from_str(json).unwrap()
    }

    const CAP: usize = 1024;

    fn owned(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn args(v: &[&str]) -> Vec<Arg> {
        parse_args(&owned(v), CAP).unwrap()
    }

    const GET: &str = r#"{"id":"get_user","method":"GET","path":"/users/{id}/repos","summary":"s",
      "params":[
        {"name":"id","in":"path","required":true,"type":"string"},
        {"name":"limit","in":"query","type":"integer"},
        {"name":"fork","in":"query","type":"boolean"},
        {"name":"kind","in":"query","type":"string","enum":["a","b"]},
        {"name":"tag","in":"query","type":"array"},
        {"name":"X-Trace","in":"header","type":"string"},
        {"name":"depth","in":"query","required":true,"type":"integer","default":2}]}"#;

    #[test]
    fn a_path_value_is_one_encoded_segment() {
        let o = op(GET);
        let b = build_operation(&o, &args(&["id=a/b?c#d e", "limit=5"]), None).unwrap();
        assert_eq!(b.path, "/users/a%2Fb%3Fc%23d%20e/repos");
        for bad in [".", "..", ""] {
            let e = build_operation(&o, &args(&[&format!("id={bad}")]), None);
            assert!(e.is_err(), "{bad:?}");
        }
        // A value cannot add a segment, however it is spelled.
        let b = build_operation(&o, &args(&["id=../../etc/passwd"]), None).unwrap();
        assert_eq!(b.path, "/users/..%2F..%2Fetc%2Fpasswd/repos");
    }

    #[test]
    fn arguments_are_coerced_and_checked_before_anything_is_sent() {
        let o = op(GET);
        let b = build_operation(
            &o,
            &args(&[
                "id=7",
                "limit=5",
                "fork=true",
                "kind=b",
                "tag=x",
                "tag=y z",
                "X-Trace=t1",
            ]),
            None,
        )
        .unwrap();
        assert_eq!(
            query_string(&b.query),
            "?limit=5&fork=true&kind=b&tag=x&tag=y%20z&depth=2"
        );
        assert_eq!(b.headers, vec![("X-Trace".to_owned(), "t1".to_owned())]);
        for (bad, why) in [
            (vec!["id=1", "limit=five"], "integer"),
            (vec!["id=1", "fork=yes"], "true or false"),
            (vec!["id=1", "kind=c"], "not one of a, b"),
            (vec!["id=1", "nope=1"], "unknown argument"),
            (vec!["limit=1"], "missing required id"),
            (vec!["id=1", "limit=1", "limit=2"], "more than once"),
            (vec!["id=1", "limit:=3"], "body fields"),
        ] {
            let e = build_operation(&o, &args(&bad), None).unwrap_err();
            assert!(e.contains(why), "{bad:?}: {e}");
        }
    }

    #[test]
    fn credential_headers_are_never_built() {
        let o = op(r#"{"id":"x","method":"GET","path":"/x","summary":"s",
            "params":[{"name":"Authorization","in":"header","type":"string"}]}"#);
        let e = build_operation(&o, &args(&["Authorization=Bearer abc"]), None).unwrap_err();
        assert!(e.contains("cannot be set"), "{e}");
        for h in ["Cookie", "X-Aurora-Connection-Id", "Proxy-Foo", "Host"] {
            assert!(header_forbidden(h), "{h}");
        }
    }

    #[test]
    fn the_context_header_is_the_one_other_aurora_header_an_operation_may_set() {
        let o = op(r#"{"id":"x","method":"PUT","path":"/x","summary":"s",
            "params":[{"name":"X-Aurora-Context","in":"header","required":true,"type":"string"}]}"#);
        let b = build_operation(
            &o,
            &args(&["X-Aurora-Context=project=1; merge_request=2"]),
            None,
        )
        .unwrap();
        assert_eq!(
            b.headers,
            [(
                "X-Aurora-Context".to_owned(),
                "project=1; merge_request=2".to_owned()
            )]
        );
        let e = build_operation(&o, &args(&[]), None).unwrap_err();
        assert!(e.contains("missing required X-Aurora-Context"), "{e}");
        for h in ["X-Aurora-Context-Id", "X-Aurora-Batch-Id"] {
            assert!(header_forbidden(h), "{h}");
        }
    }

    #[test]
    fn bodies_are_built_from_top_level_fields_or_taken_whole() {
        let o = op(
            r#"{"id":"mk","method":"POST","path":"/things","summary":"s",
            "body":{"content_type":"application/json","fields":[
              {"name":"name","type":"string","required":true},
              {"name":"size","type":"integer"},
              {"name":"meta","type":"json"}]}}"#,
        );
        let b =
            build_operation(&o, &args(&["name=n", "size=3", "meta:={\"a\":[1]}"]), None).unwrap();
        let v: Value = serde_json::from_slice(&b.body.unwrap().bytes).unwrap();
        assert_eq!(v, serde_json::json!({"name":"n","size":3,"meta":{"a":[1]}}));
        // `--body` replaces the fields; field names are then unknown.
        let w = build_operation(&o, &[], Some(b"{\"x\":1}".to_vec())).unwrap();
        assert_eq!(w.body.unwrap().bytes, b"{\"x\":1}");
        assert!(build_operation(&o, &args(&["name=n"]), Some(vec![])).is_err());
        assert!(build_operation(&o, &args(&["size=3"]), None).is_err());
    }

    /// A file in the temp directory, removed when dropped.
    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(tag: &str, content: &[u8]) -> Self {
            let p = std::env::temp_dir()
                .join(format!("aurora-agent-args-{}-{tag}", std::process::id()));
            std::fs::write(&p, content).unwrap();
            Self(p)
        }

        fn arg(&self, head: &str) -> String {
            format!("{head}=@{}", self.0.display())
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    const NOTE: &str = r#"{"id":"mk","method":"POST","path":"/notes","summary":"s",
      "body":{"content_type":"application/json","fields":[
        {"name":"body","type":"string","required":true},
        {"name":"labels","type":"array"},
        {"name":"size","type":"integer"},
        {"name":"meta","type":"json"}]}}"#;

    #[test]
    fn a_file_argument_builds_the_body_with_the_files_text() {
        let comment = TempFile::new("comment.md", b"# Title\n\nSee @alice.\n");
        let label = TempFile::new("label.txt", b"bug\n");
        let size = TempFile::new("size.txt", b"7\n");
        let meta = TempFile::new("meta.json", b"{\"a\":[1]}\n");
        let b = build_operation(
            &op(NOTE),
            &args(&[
                &comment.arg("body"),
                &label.arg("labels"),
                "labels=\\@team",
                &size.arg("size"),
                &meta.arg("meta:"),
            ]),
            None,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&b.body.unwrap().bytes).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"body":"# Title\n\nSee @alice.","labels":["bug","@team"],
              "size":7,"meta":{"a":[1]}})
        );
        // A `json` field still takes only `:=`.
        let e =
            build_operation(&op(NOTE), &args(&["body=b", &meta.arg("meta")]), None).unwrap_err();
        assert!(e.contains("this field is JSON; pass it as meta:="), "{e}");
    }

    #[test]
    fn a_form_body_is_encoded_and_multipart_is_refused() {
        let f = op(r#"{"id":"f","method":"POST","path":"/f","summary":"s",
            "body":{"content_type":"application/x-www-form-urlencoded","fields":[
              {"name":"a b","type":"string"}]}}"#);
        let b = build_operation(&f, &args(&["a b=c&d"]), None).unwrap();
        assert_eq!(b.body.unwrap().bytes, b"a%20b=c%26d");
        let m = op(r#"{"id":"m","method":"POST","path":"/m","summary":"s",
            "body":{"content_type":"multipart/form-data","fields":[{"name":"a","type":"string"}]}}"#);
        assert!(build_operation(&m, &args(&["a=1"]), None).is_err());
    }

    #[test]
    fn path_option_refuses_anything_that_is_not_a_path() {
        for ok in ["/", "/a/b", "/a%20b/c;d=e:f@g", "/v1/things/*"] {
            validate_path(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in [
            "a/b",
            "//evil.test/x",
            "https://evil.test/x",
            "/a?b=1",
            "/a#f",
            "/a b",
            "/a\\b",
            "/../x",
            "/a/./b",
            "/a/%2e%2E/b",
            "/a%zz",
            "/a%2",
            "/a\n",
        ] {
            assert!(validate_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn adhoc_arguments_are_query_or_json_fields() {
        let b = build_adhoc("/things", "post", &args(&["q=a b", "n:=3"]), None).unwrap();
        assert_eq!(b.method, "POST");
        assert_eq!(query_string(&b.query), "?q=a%20b");
        assert_eq!(b.body.unwrap().bytes, b"{\"n\":3}");
    }

    #[test]
    fn argument_syntax() {
        assert_eq!(
            args(&["a=b=c", "k:={\"x\":1}"]),
            vec![
                Arg::Plain("a".into(), "b=c".into()),
                Arg::Raw("k".into(), serde_json::json!({"x":1}))
            ]
        );
        for bad in ["novalue", "=x", ":=1", "k:={", "k:=@"] {
            assert!(parse_args(&owned(&[bad]), CAP).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_leading_at_names_a_file_and_the_path_is_taken_as_written() {
        let read = |p: &str, limit: u64| {
            assert_eq!(
                limit,
                CAP as u64 + 1,
                "never more than one byte over the cap"
            );
            Ok(format!("<{p}>").into_bytes())
        };
        assert_eq!(
            parse_args_with(
                &owned(&["a=@~/*.md", "b=@@x", "c= @x", "d=x@y", "e=\\@x", "f=@-"]),
                CAP,
                read
            )
            .unwrap(),
            [
                ("a", "<~/*.md>"),
                ("b", "<@x>"),
                ("c", " @x"),
                ("d", "x@y"),
                ("e", "@x"),
                ("f", "<->"),
            ]
            .map(|(n, v)| Arg::Plain(n.into(), v.into()))
        );
    }

    #[test]
    fn the_cap_covers_each_file_and_all_the_values_together() {
        let read = |p: &str, limit: u64| {
            let n: u64 = p.parse().unwrap();
            Ok(vec![b'a'; usize::try_from(n.min(limit)).unwrap()])
        };
        let parse = |v: &[&str]| parse_args_with(&owned(v), CAP, read);
        assert!(parse(&["a=@1024"]).is_ok());
        let e = parse(&["a=@1025"]).unwrap_err();
        assert_eq!(
            e,
            "argument a: file \"1025\" is over 1024 bytes; nothing was sent"
        );
        assert!(parse(&["a=@1020", "b=1234"]).is_ok());
        for second in ["b=12345", "b=@5", "b:=12345"] {
            let e = parse(&["a=@1020", second]).unwrap_err();
            assert!(e.contains("arguments together are over"), "{second}: {e}");
        }
    }

    /// `apply_suggestion` as the shipped file declares it: a header, a path id, and one optional
    /// JSON body field.
    const APPLY: &str = r#"{"id":"apply_suggestion","method":"PUT","path":"/api/v4/suggestions/{id}/apply",
      "summary":"s","params":[
        {"name":"id","in":"path","required":true,"type":"integer"},
        {"name":"X-Aurora-Context","in":"header","required":true,"type":"string"}],
      "body":{"content_type":"application/json","fields":[
        {"name":"commit_message","type":"string","description":"Commit message"}]}}"#;

    const CREATE_ISSUE: &str = r#"{"id":"create_issue","method":"POST","path":"/api/v4/projects/{id}/issues",
      "summary":"s","params":[{"name":"id","in":"path","required":true,"type":"string"}],
      "body":{"content_type":"application/json","fields":[
        {"name":"title","type":"string","required":true},
        {"name":"labels","type":"string","description":"Comma-separated label names"},
        {"name":"weight","type":"integer"}]}}"#;

    #[test]
    fn a_json_body_with_no_fields_is_an_empty_object_and_the_header_stays_a_header() {
        let ctx = "X-Aurora-Context=project=123; merge_request=45";
        let b = build_operation(&op(APPLY), &args(&["id=27", ctx]), None).unwrap();
        assert_eq!(
            (b.method.as_str(), b.path.as_str()),
            ("PUT", "/api/v4/suggestions/27/apply")
        );
        assert_eq!(
            b.headers,
            [(
                "X-Aurora-Context".to_owned(),
                "project=123; merge_request=45".to_owned()
            )]
        );
        let body = b.body.expect("a JSON body, not no body");
        assert_eq!(body.content_type, "application/json");
        let v: Value = serde_json::from_slice(&body.bytes).unwrap();
        assert_eq!(v, serde_json::json!({}));
        // With the field, the body holds only it.
        let b = build_operation(
            &op(APPLY),
            &args(&["id=27", ctx, "commit_message=Apply it"]),
            None,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&b.body.unwrap().bytes).unwrap();
        assert_eq!(v, serde_json::json!({"commit_message":"Apply it"}));
        // `--body` is unchanged: no body, no fields.
        let w = build_operation(
            &op(APPLY),
            &args(&["id=27", ctx]),
            Some(b"{\"commit_message\":\"x\"}".to_vec()),
        )
        .unwrap();
        assert_eq!(w.body.unwrap().bytes, b"{\"commit_message\":\"x\"}");
    }

    #[test]
    fn a_form_body_with_no_fields_sends_no_body() {
        let f = op(r#"{"id":"f","method":"POST","path":"/f","summary":"s",
            "body":{"content_type":"application/x-www-form-urlencoded","fields":[
              {"name":"a","type":"string"}]}}"#);
        assert_eq!(build_operation(&f, &[], None).unwrap().body, None);
    }

    #[test]
    fn a_field_of_the_wrong_json_type_is_refused_before_sending() {
        let o = op(CREATE_ISSUE);
        // An object passes for a `string` field: the operations file has no object type, so a
        // field that holds one is declared `string` and given as `name:=<json>`.
        assert!(
            build_operation(&o, &args(&["id=1", "title=t", "labels:={\"a\":1}"]), None).is_ok()
        );
        for given in ["labels:=[]", "labels:=[\"bug\",\"ui\"]", "labels:=7"] {
            let e = build_operation(&o, &args(&["id=1", "title=t", given]), None).unwrap_err();
            assert!(
                e.starts_with(
                    "labels is a string here (Comma-separated label names): pass labels="
                ),
                "{given}: {e}"
            );
            assert!(!e.contains('\n'), "one line: {e}");
        }
        let e = build_operation(
            &o,
            &args(&["id=1", "title=t", "labels:=[\"bug\",\"ui\"]"]),
            None,
        )
        .unwrap_err();
        assert!(e.contains("pass labels=bug,ui, not labels:=[...]"), "{e}");
        let e =
            build_operation(&o, &args(&["id=1", "title=t", "weight:=\"5\""]), None).unwrap_err();
        assert!(e.starts_with("weight is an integer here"), "{e}");
        let e = build_operation(&o, &args(&["id=1", "title=t", "weight:=1.5"]), None).unwrap_err();
        assert!(e.starts_with("weight is an integer here"), "{e}");
        // The right forms build.
        let b = build_operation(&o, &args(&["id=1", "title=t", "labels=bug,ui"]), None).unwrap();
        let v: Value = serde_json::from_slice(&b.body.unwrap().bytes).unwrap();
        assert_eq!(v, serde_json::json!({"title":"t","labels":"bug,ui"}));
        let b = build_operation(&o, &args(&["id=1", "title:=\"t\"", "weight:=5"]), None).unwrap();
        let v: Value = serde_json::from_slice(&b.body.unwrap().bytes).unwrap();
        assert_eq!(v, serde_json::json!({"title":"t","weight":5}));
        let b = build_operation(&o, &args(&["id=1", "title=t", "weight=5"]), None).unwrap();
        let v: Value = serde_json::from_slice(&b.body.unwrap().bytes).unwrap();
        assert_eq!(v, serde_json::json!({"title":"t","weight":5}));
    }

    #[test]
    fn every_declared_type_checks_the_json_kind_it_is_given() {
        let kinds = [
            ("string", "\"a\"", "1"),
            ("integer", "3", "\"3\""),
            ("number", "3.5", "\"3.5\""),
            ("boolean", "true", "\"true\""),
            ("array", "[1]", "{}"),
            ("object", "{}", "[]"),
            ("json", "[1]", "[1]"),
        ];
        for (ty, good, bad) in kinds {
            let o = op(&format!(
                r#"{{"id":"x","method":"POST","path":"/x","summary":"s","body":{{"content_type":"application/json",
                "fields":[{{"name":"f","type":"{ty}"}}]}}}}"#
            ));
            assert!(
                build_operation(&o, &args(&[&format!("f:={good}")]), None).is_ok(),
                "{ty}"
            );
            if ty != "json" {
                let e = build_operation(&o, &args(&[&format!("f:={bad}")]), None).unwrap_err();
                assert!(e.starts_with(&format!("f is ")), "{ty}: {e}");
            }
        }
    }

    #[test]
    fn a_long_path_is_cut_in_the_message() {
        let e = parse_args(&[format!("a=@{}", "x".repeat(5000))], CAP).unwrap_err();
        assert!(e.chars().count() < 600, "{}", e.len());
    }
}
