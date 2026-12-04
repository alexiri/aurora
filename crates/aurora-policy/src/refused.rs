//! Request headers and parameters an app never takes (`apps[].refuse`, `09 §3.4`): a way a
//! service lets one request act as somebody else. The gateway refuses such a request.
//!
//! Every reading here only ever refuses, so it is as wide as the loosest receiver: a parameter
//! name is read percent-decoded, without case, with the leading brackets and white space a
//! query parser drops and up to the next bracket (`sudo[]` is `sudo`), and a body a service
//! would take parameters from that cannot be read in full is refused too.

use percent_encoding::percent_decode;

use crate::json::{self, Node, fold};

/// Why a request may not be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused<'a> {
    /// It carries this refused header.
    Header(&'a str),
    /// Its query string carries this refused parameter.
    Query(&'a str),
    /// Its body carries this refused parameter.
    Body(&'a str),
    /// Its body is one parameters are read from, and it cannot be checked: why.
    Unreadable(&'static str),
}

/// A parameter name as a receiver may file it.
fn key(name: &str) -> String {
    let blank = |c: char| c.is_whitespace() || c == '\0';
    let name = name.trim_start_matches(|c| blank(c) || matches!(c, '[' | ']'));
    let name = name.split(['[', ']']).next().unwrap_or_default();
    fold(name.trim_matches(blank)).collect()
}

fn listed<'a>(refused: &'a [String], name: &str) -> Option<&'a str> {
    let name = key(name);
    refused.iter().find(|r| key(r) == name).map(String::as_str)
}

fn decoded(raw: &[u8]) -> String {
    percent_decode(raw).decode_utf8_lossy().into_owned()
}

/// The refused header among `names`, in any case and with `_` read as `-`.
pub fn header<'a, 'n>(
    refused: &'a [String],
    names: impl IntoIterator<Item = &'n str>,
) -> Option<Refused<'a>> {
    let plain = |s: &str| s.trim().replace('_', "-").to_ascii_lowercase();
    names.into_iter().find_map(|n| {
        let n = plain(n);
        refused
            .iter()
            .find(|r| plain(r) == n)
            .map(|r| Refused::Header(r))
    })
}

/// The refused parameter among the pairs of `raw`, a query string or an urlencoded form: pairs
/// end at `&` and at `;`.
fn pair<'a>(refused: &'a [String], raw: &[u8]) -> Option<&'a str> {
    raw.split(|b| matches!(b, b'&' | b';')).find_map(|p| {
        let name = p.split(|b| *b == b'=').next().unwrap_or_default();
        let spaced: Vec<u8> = name
            .iter()
            .map(|b| if *b == b'+' { b' ' } else { *b })
            .collect();
        listed(refused, &decoded(&spaced))
    })
}

/// The refused parameter of a query string.
pub fn query<'a>(refused: &'a [String], query: &str) -> Option<Refused<'a>> {
    pair(refused, query.as_bytes()).map(Refused::Query)
}

/// How a receiver may read parameters from a body.
#[derive(Debug, Clone, Copy, Default)]
struct Readings {
    json: bool,
    /// It says it is JSON (else it is only read as JSON if it looks like it).
    declared_json: bool,
    form: bool,
    multipart: bool,
    xml: bool,
}

impl Readings {
    /// Every reading of every `Content-Type` the request carries. Without one, a receiver reads
    /// JSON or a form.
    fn of(content_types: &[&str]) -> Self {
        let mut r = Self::default();
        let mut declared = false;
        for value in content_types {
            let media = value.split(';').next().unwrap_or_default().trim();
            if media.is_empty() {
                continue;
            }
            declared = true;
            let media = media.to_ascii_lowercase();
            // A value that is not text could name anything.
            let unreadable = media.contains('\u{fffd}');
            r.declared_json |= unreadable || media.contains("json");
            r.form |= unreadable || media.contains("x-www-form-urlencoded");
            r.multipart |= unreadable || media.contains("multipart/");
            r.xml |= unreadable || media.contains("xml");
        }
        r.json = r.declared_json;
        if !declared {
            r.json = true;
            r.form = true;
        }
        r
    }

    fn any(self) -> bool {
        self.json || self.form || self.multipart || self.xml
    }
}

/// Whether parameters are read from a body sent with these `Content-Type` values: only such a
/// body has to be buffered and checked.
pub fn reads_body(content_types: &[&str]) -> bool {
    Readings::of(content_types).any()
}

/// The refused parameter of a body, or why the body cannot be checked. `encoded`: it carries a
/// `Content-Encoding` other than `identity`. `truncated`: it is longer than what was read.
pub fn body<'a>(
    refused: &'a [String],
    content_types: &[&str],
    encoded: bool,
    body: &[u8],
    truncated: bool,
) -> Option<Refused<'a>> {
    let r = Readings::of(content_types);
    if refused.is_empty() || !r.any() || (body.is_empty() && !truncated) {
        return None;
    }
    if encoded {
        return Some(Refused::Unreadable("it is compressed"));
    }
    if truncated {
        return Some(Refused::Unreadable("it is too long to be checked in full"));
    }
    if r.json {
        match json::parse(body) {
            Some(Node::Object(members)) => {
                if let Some(p) = members.iter().find_map(|(k, _)| {
                    let k: String = fold(k).collect();
                    refused
                        .iter()
                        .find(|r| fold(r).collect::<String>() == k)
                        .map(String::as_str)
                }) {
                    return Some(Refused::Body(p));
                }
            }
            Some(_) => {}
            None if r.declared_json || looks_like_json(body) => {
                return Some(Refused::Unreadable("it is not valid JSON"));
            }
            None => {}
        }
    }
    if r.form
        && let Some(p) = pair(refused, body)
    {
        return Some(Refused::Body(p));
    }
    if r.multipart
        && let Some(p) = part_name(refused, body)
    {
        return Some(Refused::Body(p));
    }
    if r.xml {
        if body.contains(&0) {
            return Some(Refused::Unreadable("it is not UTF-8 XML"));
        }
        let text: String = fold(&String::from_utf8_lossy(body)).collect();
        if let Some(p) = refused
            .iter()
            .find(|r| text.contains(&fold(r).collect::<String>()))
        {
            return Some(Refused::Body(p));
        }
    }
    None
}

/// Whether a body without a content type starts like JSON some parser would take.
fn looks_like_json(body: &[u8]) -> bool {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    let body = body.trim_ascii_start();
    matches!(body.first(), Some(b'{' | b'[')) || body.starts_with(b"/*") || body.starts_with(b"//")
}

/// A refused name given to a part of a multipart body. Every line anywhere in the body that
/// reads as a part's `Content-Disposition`, `Content-ID` or `Content-Type` header counts, so
/// that no reading of the boundaries can hide one.
fn part_name<'a>(refused: &'a [String], body: &[u8]) -> Option<&'a str> {
    let text = String::from_utf8_lossy(body);
    let mut headers: Vec<String> = Vec::new();
    for line in text
        .split('\n')
        .flat_map(|l| l.trim_end_matches('\r').split('\r'))
    {
        match headers.last_mut() {
            // A folded header goes on in the next line.
            Some(last) if line.starts_with([' ', '\t']) => last.push_str(line),
            _ => headers.push(line.to_owned()),
        }
    }
    headers.iter().find_map(|h| {
        let (name, value) = h.split_once(':')?;
        match name.trim().to_ascii_lowercase().as_str() {
            // Receivers name a part without a disposition name by these.
            "content-id" | "content-type" => listed(refused, value.trim()),
            "content-disposition" => disposition_name(refused, value),
            _ => None,
        }
    })
}

/// A refused value of any `name`, `name*` or `filename` parameter of a `Content-Disposition`.
fn disposition_name<'a>(refused: &'a [String], value: &str) -> Option<&'a str> {
    let lower = value.to_ascii_lowercase();
    lower.match_indices("name").find_map(|(at, _)| {
        let rest = value.get(at + "name".len()..)?;
        let (extended, rest) = match rest.strip_prefix('*') {
            Some(r) => (true, r),
            None => (false, rest),
        };
        let rest = rest.trim_start().strip_prefix('=')?.trim_start();
        let raw = match rest.strip_prefix('"') {
            Some(quoted) => {
                let mut out = String::new();
                let mut chars = quoted.chars();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => out.extend(chars.next()),
                        c => out.push(c),
                    }
                }
                out
            }
            None => rest.split(';').next().unwrap_or_default().trim().to_owned(),
        };
        // `charset'language'value`.
        let raw = if extended {
            raw.splitn(3, '\'').last().unwrap_or_default().to_owned()
        } else {
            raw
        };
        listed(refused, &raw).or_else(|| listed(refused, &decoded(raw.as_bytes())))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sudo() -> Vec<String> {
        vec!["sudo".to_owned()]
    }

    #[test]
    fn a_name_is_read_as_the_loosest_receiver_reads_it() {
        let r = sudo();
        for q in [
            "sudo=1",
            "SuDo=1",
            "a=1&%73udo=1",
            "a=1;sudo=1",
            "sudo",
            "sudo[]=1",
            "[sudo]=1",
            "]sudo=1",
            "+sudo=1",
            "%09sudo=1",
            "sudo%00=1",
            "%C5%BFudo=1",
        ] {
            assert_eq!(query(&r, q), Some(Refused::Query("sudo")), "{q}");
        }
        for q in [
            "",
            "a=sudo",
            "sudoers=1",
            "a[sudo]=1",
            "a=%26sudo%3D1",
            "su+do=1",
        ] {
            assert_eq!(query(&r, q), None, "{q}");
        }
        let h = vec!["Sudo".to_owned()];
        assert_eq!(
            header(&h, ["accept", "sudo"]),
            Some(Refused::Header("Sudo"))
        );
        assert_eq!(header(&h, ["x-sudo", "sudo-x"]), None);
        let h = vec!["x-run-as".to_owned()];
        assert!(header(&h, ["X_Run_As"]).is_some());
    }

    #[test]
    fn only_a_body_parameters_are_read_from_is_checked() {
        for types in [
            &[][..],
            &["application/json"][..],
            &["application/vnd.git-lfs+json; charset=utf-8"][..],
            &["application/x-www-form-urlencoded"][..],
            &["multipart/form-data; boundary=x"][..],
            &["text/xml"][..],
            &["text/plain", "application/json"][..],
        ] {
            assert!(reads_body(types), "{types:?}");
        }
        for types in [
            &["application/octet-stream"][..],
            &["text/plain"][..],
            &["application/x-git-receive-pack-request"][..],
        ] {
            assert!(!reads_body(types), "{types:?}");
            assert_eq!(body(&sudo(), types, true, b"sudo=1", true), None);
        }
    }

    #[test]
    fn a_body_that_cannot_be_checked_is_refused() {
        let r = sudo();
        let json = &["application/json"][..];
        for (types, encoded, bytes, truncated) in [
            (json, true, &b"{}"[..], false),
            (json, false, &b"{}"[..], true),
            (json, false, &b"{\"a\":1,}"[..], false),
            (&[][..], false, &b" {\"a\":NaN}"[..], false),
            (&[][..], false, &b"/*c*/{}"[..], false),
        ] {
            assert!(
                matches!(
                    body(&r, types, encoded, bytes, truncated),
                    Some(Refused::Unreadable(_))
                ),
                "{types:?} {bytes:?}"
            );
        }
        assert_eq!(body(&r, json, true, b"", false), None);
        assert_eq!(body(&[], json, true, b"x", true), None);
    }
}
