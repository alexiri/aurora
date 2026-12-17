//! A `git push`'s update list (`09 §3.4`, *A push's update list*): the commands a receive-pack
//! request starts with, read for certain or not at all.
//!
//! Pure: it reads the buffered prefix of the body and never anything after the list's flush
//! (not push options, not the pack). Every doubt is [`PushUpdates::Unreadable`], which the
//! matcher sends to the stricter route; a prefix of a valid body is either read as the same
//! commands or unreadable, never a different list.
//!
//! A signed push (a list that starts with a push certificate) is not read: there is one way to
//! read the commands, not two.

use std::io::Read;

use aurora_core::limits::PUSH_UPDATES_PREFIX_MAX;
use aurora_core::sanitize::is_stripped;
use flate2::read::GzDecoder;

/// The media type of a receive-pack request body.
pub const RECEIVE_PACK_REQUEST: &str = "application/x-git-receive-pack-request";
/// The longest capability list read (the bytes after the first command's NUL).
const CAPABILITIES_MAX: usize = 1024;
/// The longest pkt-line git writes (`LARGE_PACKET_MAX`).
const PKT_MAX: usize = 65520;
/// The most characters of a ref name: it has to fit whole on a card row.
pub const REF_NAME_CHARS_MAX: usize = 150;

/// What a command does to its ref.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Create,
    Update,
    Delete,
}

/// One command of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefCommand {
    pub kind: RefKind,
    pub name: String,
    pub old: String,
    pub new: String,
}

impl RefCommand {
    /// Whether the ref lives under `refs/tags/`. The prefix is read without case: a server on a
    /// case-folding file system files `refs/Tags/x` with the tags.
    pub fn is_tag(&self) -> bool {
        let n = self.name.as_bytes();
        n.len() >= 10 && n[..10].eq_ignore_ascii_case(b"refs/tags/")
    }

    /// What a person decides about separately (D-575): a delete of any ref, or an update of a
    /// tag (a tag that moves is an overwrite). Creating a tag or a branch and updating a branch
    /// are not. The one place that says so, for the matcher and the card alike.
    pub fn is_destructive(&self) -> bool {
        match self.kind {
            RefKind::Delete => true,
            RefKind::Update => self.is_tag(),
            RefKind::Create => false,
        }
    }
}

/// A push's update list as the gateway reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushUpdates {
    /// Read for certain: the commands in order (none for the probe).
    Read { commands: Vec<RefCommand> },
    /// Not read for certain: the stricter route.
    Unreadable,
}

impl PushUpdates {
    /// Read for certain, and no command is destructive. The milder route's push.
    pub fn is_plain(&self) -> bool {
        match self {
            Self::Read { commands } => !commands.iter().any(RefCommand::is_destructive),
            Self::Unreadable => false,
        }
    }
}

/// Reads the update list of a receive-pack `POST`. `prefix` is the buffered start of the body
/// as received (still encoded), `truncated` that the body went on past it. `content_encoding`
/// is the header value, several headers joined with a comma.
pub fn read_push_updates(
    content_type: Option<&str>,
    content_encoding: Option<&str>,
    prefix: &[u8],
    truncated: bool,
) -> PushUpdates {
    match read_list(content_type, content_encoding, prefix, truncated) {
        Some((commands, _)) => PushUpdates::Read { commands },
        None => PushUpdates::Unreadable,
    }
}

/// (FIX-384, C-1284) Whether the client of a receive-pack `POST` asked for the sideband
/// (`side-band-64k` or `side-band` in the capabilities of the first command), so that the
/// server may talk to it between the request and the answer. Only a list that is read for
/// certain says so: every doubt is `false`, which is the behaviour without a sideband.
pub fn wants_sideband(
    content_type: Option<&str>,
    content_encoding: Option<&str>,
    prefix: &[u8],
    truncated: bool,
) -> bool {
    read_list(content_type, content_encoding, prefix, truncated).is_some_and(|(_, caps)| {
        caps.split(|b| *b == b' ')
            .any(|c| c == b"side-band-64k" || c == b"side-band")
    })
}

/// The commands and the capability bytes of the first command, `None` unless read for certain.
fn read_list(
    content_type: Option<&str>,
    content_encoding: Option<&str>,
    prefix: &[u8],
    truncated: bool,
) -> Option<(Vec<RefCommand>, Vec<u8>)> {
    if !content_type.is_some_and(|t| t.eq_ignore_ascii_case(RECEIVE_PACK_REQUEST)) {
        return None;
    }
    let decoded;
    let data: &[u8] = match content_encoding.map(str::trim) {
        None => bounded(prefix),
        Some(e) if e.eq_ignore_ascii_case("identity") => bounded(prefix),
        Some(e) if e.eq_ignore_ascii_case("gzip") || e.eq_ignore_ascii_case("x-gzip") => {
            decoded = inflate(prefix, truncated)?;
            &decoded
        }
        Some(_) => return None,
    };
    parse(data)
}

fn bounded(prefix: &[u8]) -> &[u8] {
    &prefix[..prefix.len().min(PUSH_UPDATES_PREFIX_MAX)]
}

/// Inflates a gzip body no further than the limit: a bomb never allocates more. A stream that
/// is damaged is unreadable; one whose buffered bytes simply end (the body went on) gives what
/// was decoded, which the parser accepts only if the list ended inside it.
fn inflate(prefix: &[u8], truncated: bool) -> Option<Vec<u8>> {
    let mut dec = GzDecoder::new(prefix);
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    while out.len() < PUSH_UPDATES_PREFIX_MAX {
        let want = chunk.len().min(PUSH_UPDATES_PREFIX_MAX - out.len());
        match dec.read(&mut chunk[..want]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && truncated => break,
            Err(_) => return None,
        }
    }
    Some(out)
}

fn hex_len(h: &[u8]) -> Option<usize> {
    if h.len() != 4 || !h.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    usize::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()
}

fn is_id(s: &[u8], len: usize) -> bool {
    s.len() == len && s.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_zero(s: &[u8]) -> bool {
    s.iter().all(|b| *b == b'0')
}

/// The commands of the list and the capability bytes of its first command, `None` unless it is
/// read for certain.
fn parse(data: &[u8]) -> Option<(Vec<RefCommand>, Vec<u8>)> {
    let mut pos = 0usize;
    let mut idlen: Option<usize> = None;
    let mut commands: Vec<RefCommand> = Vec::new();
    let mut capabilities: Vec<u8> = Vec::new();
    loop {
        let n = hex_len(data.get(pos..pos.checked_add(4)?)?)?;
        if n == 0 {
            return Some((commands, capabilities));
        }
        if !(4..=PKT_MAX).contains(&n) {
            return None;
        }
        let line = data.get(pos + 4..pos.checked_add(n)?)?;
        pos += n;
        if let Some(id) = line.strip_prefix(b"shallow ") {
            let len = idlen.unwrap_or(id.len());
            if !commands.is_empty() || !matches!(len, 40 | 64) || !is_id(id, len) {
                return None;
            }
            idlen = Some(len);
            continue;
        }
        let first = commands.is_empty();
        let (cmd, caps) = match line.iter().position(|b| *b == 0) {
            Some(i) if first => (&line[..i], Some(&line[i + 1..])),
            Some(_) => return None,
            None => (line, None),
        };
        if caps.is_some_and(|c| {
            c.len() > CAPABILITIES_MAX || !c.iter().all(|b| (0x20..=0x7e).contains(b))
        }) {
            return None;
        }
        if let Some(c) = caps {
            capabilities = c.to_vec();
        }
        let len = match idlen {
            Some(l) => l,
            None if cmd.get(40) == Some(&b' ') => 40,
            None if cmd.get(64) == Some(&b' ') => 64,
            None => return None,
        };
        idlen = Some(len);
        let old = cmd.get(..len)?;
        let new = cmd.get(len + 1..2 * len + 1)?;
        if cmd.get(len) != Some(&b' ')
            || cmd.get(2 * len + 1) != Some(&b' ')
            || !is_id(old, len)
            || !is_id(new, len)
        {
            return None;
        }
        let name = std::str::from_utf8(&cmd[2 * len + 2..]).ok()?;
        if !valid_ref_name(name) {
            return None;
        }
        let kind = match (is_zero(old), is_zero(new)) {
            (true, true) => return None,
            (true, false) => RefKind::Create,
            (false, true) => RefKind::Delete,
            (false, false) => RefKind::Update,
        };
        commands.push(RefCommand {
            kind,
            name: name.to_owned(),
            old: String::from_utf8_lossy(old).into_owned(),
            new: String::from_utf8_lossy(new).into_owned(),
        });
    }
}

/// A name git stores a ref under, that a card can show whole: it starts with `refs/`, has no
/// control, white space, bidirectional or format character, no quote or backslash, and breaks
/// none of git's own rules (`..`, `@{`, a component that starts with a dot or ends in `.lock`,
/// `~ ^ : ? * [`). A name the reader cannot place is not read.
pub fn valid_ref_name(name: &str) -> bool {
    if !name.starts_with("refs/") || name.len() == 5 || name.chars().count() > REF_NAME_CHARS_MAX {
        return false;
    }
    if name.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || is_stripped(c)
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '"' | '\\')
    }) {
        return false;
    }
    if name.contains("..") || name.contains("@{") || name.ends_with('/') || name.ends_with('.') {
        return false;
    }
    name.split('/')
        .all(|c| !c.is_empty() && !c.starts_with('.') && !c.ends_with(".lock"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use proptest::prelude::*;
    use std::io::Write;

    const Z40: &str = "0000000000000000000000000000000000000000";
    const A40: &str = "1111111111111111111111111111111111111111";
    const B40: &str = "2222222222222222222222222222222222222222";

    fn pkt(data: &[u8]) -> Vec<u8> {
        let mut v = format!("{:04x}", data.len() + 4).into_bytes();
        v.extend_from_slice(data);
        v
    }

    fn cmd_line(old: &str, new: &str, name: &str, caps: Option<&str>) -> Vec<u8> {
        let mut d = format!("{old} {new} {name}").into_bytes();
        if let Some(c) = caps {
            d.push(0);
            d.extend_from_slice(c.as_bytes());
        }
        pkt(&d)
    }

    fn body(cmds: &[(&str, &str, &str)]) -> Vec<u8> {
        let mut b = Vec::new();
        for (i, (o, n, name)) in cmds.iter().enumerate() {
            b.extend(cmd_line(
                o,
                n,
                name,
                (i == 0).then_some("report-status agent=git/2"),
            ));
        }
        b.extend_from_slice(b"0000");
        b
    }

    fn read(b: &[u8]) -> PushUpdates {
        read_push_updates(Some(RECEIVE_PACK_REQUEST), None, b, false)
    }

    fn commands(b: &[u8]) -> Vec<(RefKind, String)> {
        match read(b) {
            PushUpdates::Read { commands } => {
                commands.into_iter().map(|c| (c.kind, c.name)).collect()
            }
            PushUpdates::Unreadable => panic!("unreadable"),
        }
    }

    fn gz(b: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn kinds_and_destructive() {
        let b = body(&[
            (Z40, A40, "refs/heads/new"),
            (A40, B40, "refs/heads/main"),
            (A40, Z40, "refs/heads/gone"),
            (Z40, A40, "refs/tags/v1"),
            (A40, B40, "refs/tags/v1"),
            (A40, Z40, "refs/tags/v2"),
            (A40, B40, "refs/heads/tags/x"),
        ]);
        let PushUpdates::Read { commands } = read(&b) else {
            panic!()
        };
        let d: Vec<bool> = commands.iter().map(RefCommand::is_destructive).collect();
        assert_eq!(d, [false, false, true, false, true, true, false]);
        assert_eq!(commands[3].kind, RefKind::Create);
        assert!(!read(&b).is_plain());
        assert!(read(&body(&[(Z40, A40, "refs/heads/a")])).is_plain());
    }

    #[test]
    fn a_tag_is_a_tag_whatever_the_case() {
        let b = body(&[(A40, B40, "refs/Tags/v1")]);
        assert!(!read(&b).is_plain());
        let b = body(&[(A40, B40, "refs/tags/deep/er/v1")]);
        assert!(!read(&b).is_plain());
    }

    #[test]
    fn the_probe_is_an_empty_list_read_for_certain() {
        assert_eq!(read(b"0000"), PushUpdates::Read { commands: vec![] });
        assert!(read(b"0000").is_plain());
        assert_eq!(read(b"000"), PushUpdates::Unreadable);
        assert_eq!(read(b""), PushUpdates::Unreadable);
    }

    #[test]
    fn nothing_after_the_first_flush_is_read() {
        let mut b = body(&[(Z40, A40, "refs/heads/a")]);
        // A second list with a delete, push options, a pack.
        b.extend(body(&[(A40, Z40, "refs/heads/b")]));
        b.extend_from_slice(b"PACK\0\0\0\x02");
        assert_eq!(commands(&b), vec![(RefKind::Create, "refs/heads/a".into())]);
    }

    #[test]
    fn shallow_lines_come_first() {
        let mut b = pkt(format!("shallow {A40}").as_bytes());
        b.extend(body(&[(A40, Z40, "refs/heads/gone")]));
        assert_eq!(
            commands(&b),
            vec![(RefKind::Delete, "refs/heads/gone".into())]
        );
        // After a command: unreadable.
        let mut b = cmd_line(Z40, A40, "refs/heads/a", Some("x"));
        b.extend(pkt(format!("shallow {A40}").as_bytes()));
        b.extend_from_slice(b"0000");
        assert_eq!(read(&b), PushUpdates::Unreadable);
    }

    #[test]
    fn a_signed_push_is_never_read() {
        let mut b = pkt(b"push-cert\0report-status");
        b.extend(pkt(b"certificate version 0.1\n"));
        b.extend(pkt(b"\n"));
        b.extend(pkt(format!("{Z40} {A40} refs/heads/a\n").as_bytes()));
        b.extend(pkt(b"-----BEGIN PGP SIGNATURE-----\n"));
        b.extend(pkt(b"push-cert-end\n"));
        b.extend_from_slice(b"0000");
        assert_eq!(read(&b), PushUpdates::Unreadable);
        // With a certificate and a plain delete after it: still not read.
        let mut b2 = b.clone();
        b2.extend(body(&[(A40, Z40, "refs/heads/x")]));
        assert_eq!(read(&b2), PushUpdates::Unreadable);
    }

    #[test]
    fn media_type_and_encoding() {
        let b = body(&[(Z40, A40, "refs/heads/a")]);
        let ok = |t: Option<&str>, e: Option<&str>, b: &[u8], trunc: bool| {
            matches!(read_push_updates(t, e, b, trunc), PushUpdates::Read { .. })
        };
        let t = Some(RECEIVE_PACK_REQUEST);
        assert!(ok(t, None, &b, false));
        assert!(ok(t, Some("identity"), &b, false));
        assert!(ok(t, Some("gzip"), &gz(&b), false));
        assert!(ok(t, Some("x-gzip"), &gz(&b), false));
        assert!(ok(t, Some("GZIP"), &gz(&b), false));
        assert!(!ok(t, Some("br"), &b, false));
        assert!(!ok(t, Some("gzip, gzip"), &gz(&b), false));
        assert!(!ok(t, Some("gzip, identity"), &gz(&b), false));
        assert!(!ok(t, Some(""), &b, false));
        assert!(!ok(t, Some("deflate"), &b, false));
        assert!(!ok(Some("application/octet-stream"), None, &b, false));
        assert!(!ok(
            Some("application/x-git-upload-pack-request"),
            None,
            &b,
            false
        ));
        assert!(!ok(
            Some("application/x-git-receive-pack-request; x=1"),
            None,
            &b,
            false
        ));
        assert!(!ok(None, None, &b, false));
        // gzip that says gzip but is not.
        assert!(!ok(t, Some("gzip"), &b, false));
        // damaged trailer when the body ended
        let mut g = gz(&b);
        let n = g.len();
        g[n - 5] ^= 0xff;
        assert!(!ok(t, Some("gzip"), &g, false));
    }

    #[test]
    fn a_gzip_bomb_never_inflates_past_the_limit() {
        // A list that never ends: a command line, then zeros for 10 MiB, all compressed small.
        let mut raw = cmd_line(Z40, A40, "refs/heads/a", Some("x"));
        let line = cmd_line(Z40, A40, "refs/heads/b", None);
        while raw.len() < 10 * 1024 * 1024 {
            raw.extend_from_slice(&line);
        }
        let g = gz(&raw);
        assert!(g.len() < 64 * 1024);
        assert_eq!(
            read_push_updates(Some(RECEIVE_PACK_REQUEST), Some("gzip"), &g, false),
            PushUpdates::Unreadable
        );
        let out = inflate(&g, false).unwrap();
        assert_eq!(out.len(), PUSH_UPDATES_PREFIX_MAX);
    }

    #[test]
    fn a_list_that_does_not_end_inside_the_limit_is_unreadable() {
        let mut b = Vec::new();
        let mut i = 0;
        while b.len() < PUSH_UPDATES_PREFIX_MAX + 100 {
            b.extend(cmd_line(
                Z40,
                A40,
                &format!("refs/heads/b{i}"),
                (i == 0).then_some("x"),
            ));
            i += 1;
        }
        b.extend_from_slice(b"0000");
        assert_eq!(read(&b), PushUpdates::Unreadable);
        assert_eq!(
            read_push_updates(Some(RECEIVE_PACK_REQUEST), Some("gzip"), &gz(&b), false),
            PushUpdates::Unreadable
        );
    }

    #[test]
    fn pkt_line_lengths() {
        let line = cmd_line(Z40, A40, "refs/heads/a", Some("x"));
        let mut ok = line.clone();
        ok.extend_from_slice(b"0000");
        assert!(matches!(read(&ok), PushUpdates::Read { .. }));
        for bad in [
            &b"0001"[..],
            b"0002",
            b"0003",
            b"0004",
            b"fff1",
            b"zzzz",
            b"+004",
            b"ffff",
        ] {
            let mut b = line.clone();
            b.extend_from_slice(bad);
            b.extend_from_slice(b"0000");
            assert_eq!(read(&b), PushUpdates::Unreadable, "{bad:?}");
        }
        // A first line whose length runs past the buffer.
        assert_eq!(read(b"00ffabc0000"), PushUpdates::Unreadable);
        // Upper-case hex in a length is what git reads too.
        let mut up = format!("{:04X}", line.len()).into_bytes();
        up.extend_from_slice(&line[4..]);
        up.extend_from_slice(b"0000");
        assert!(matches!(read(&up), PushUpdates::Read { .. }));
    }

    #[test]
    fn ids() {
        let up = "a".repeat(40).to_uppercase();
        for b in [
            body(&[(Z40, &up, "refs/heads/a")]),
            body(&[(Z40, &A40[..39], "refs/heads/a")]),
            // 40 and 64 mixed
            body(&[
                (Z40, A40, "refs/heads/a"),
                (&"1".repeat(64), &"2".repeat(64), "refs/heads/b"),
            ]),
            body(&[(&"0".repeat(64), A40, "refs/heads/a")]),
            body(&[(Z40, Z40, "refs/heads/a")]),
            body(&[("g".repeat(40).as_str(), A40, "refs/heads/a")]),
        ] {
            assert_eq!(read(&b), PushUpdates::Unreadable);
        }
        let h64 = "a".repeat(64);
        let z64 = "0".repeat(64);
        assert!(matches!(
            read(&body(&[
                (&z64, &h64, "refs/heads/a"),
                (&h64, &z64, "refs/heads/b")
            ])),
            PushUpdates::Read { .. }
        ));
        // shallow of another length than the commands
        let mut b = pkt(format!("shallow {}", "a".repeat(64)).as_bytes());
        b.extend(body(&[(Z40, A40, "refs/heads/a")]));
        assert_eq!(read(&b), PushUpdates::Unreadable);
    }

    #[test]
    fn names() {
        let long = format!("refs/heads/{}", "a".repeat(REF_NAME_CHARS_MAX));
        for name in [
            "heads/a",
            "refs/",
            "refs/heads/../tags/v1",
            "refs/heads/a..b",
            "refs/tags/v1^{}",
            "refs/heads/a b",
            "refs/heads/a\tb",
            "refs/heads/a\u{202e}b",
            "refs/heads/a\u{200b}b",
            "refs/heads/a\u{2028}b",
            "refs/heads/a\u{85}b",
            "refs/heads/a\x7fb",
            "refs/heads/a\"b",
            "refs/heads/a\\b",
            "refs/heads/a//b",
            "refs/heads/a/",
            "refs/heads/.hidden",
            "refs/heads/x.lock",
            "refs/heads/a.",
            "refs/heads/a@{1}",
            "refs/heads/a:b",
            "refs/heads/a*",
            "refs/heads/a\nb",
            long.as_str(),
        ] {
            assert_eq!(
                read(&body(&[(Z40, A40, name)])),
                PushUpdates::Unreadable,
                "{name:?}"
            );
        }
        for name in [
            "refs/heads/a",
            "refs/heads/feature/x-1_2",
            "refs/heads/\u{e9}t\u{e9}",
            "refs/tags/v1.0",
            "refs/merge-requests/1/head",
        ] {
            assert!(
                matches!(read(&body(&[(Z40, A40, name)])), PushUpdates::Read { .. }),
                "{name}"
            );
        }
        // NUL and invalid UTF-8 in a name
        let mut d = format!("{Z40} {A40} refs/heads/a").into_bytes();
        d.push(0xff);
        let mut b = pkt(&d);
        b.extend_from_slice(b"0000");
        assert_eq!(read(&b), PushUpdates::Unreadable);
        let mut d = format!("{Z40} {A40} refs/heads/a").into_bytes();
        d.extend_from_slice(b"\0x\0y");
        let mut b = pkt(&d);
        b.extend_from_slice(b"0000");
        assert_eq!(read(&b), PushUpdates::Unreadable);
    }

    #[test]
    fn capabilities() {
        let mk = |caps: &[u8], second: bool| {
            let mut d = format!("{Z40} {A40} refs/heads/a").into_bytes();
            d.push(0);
            d.extend_from_slice(caps);
            let mut b = pkt(&d);
            if second {
                let mut d2 = format!("{Z40} {A40} refs/heads/b").into_bytes();
                d2.push(0);
                d2.extend_from_slice(b"x");
                b.extend(pkt(&d2));
            }
            b.extend_from_slice(b"0000");
            b
        };
        assert!(matches!(
            read(&mk(b"report-status atomic push-options", false)),
            PushUpdates::Read { .. }
        ));
        assert_eq!(read(&mk(b"caf\xc3\xa9", false)), PushUpdates::Unreadable);
        assert_eq!(read(&mk(b"a\nb", false)), PushUpdates::Unreadable);
        assert_eq!(read(&mk(&[b'a'; 1025], false)), PushUpdates::Unreadable);
        assert!(matches!(
            read(&mk(&[b'a'; 1024], false)),
            PushUpdates::Read { .. }
        ));
        // capabilities after a second command
        assert_eq!(read(&mk(b"x", true)), PushUpdates::Unreadable);
        // no capabilities at all is a list
        let mut b = cmd_line(Z40, A40, "refs/heads/a", None);
        b.extend_from_slice(b"0000");
        assert!(matches!(read(&b), PushUpdates::Read { .. }));
    }

    /// (FIX-384) The sideband is asked for by one whole capability word of the first command of
    /// a list read for certain, in the plain body or the inflated one; anything else is no.
    #[test]
    fn the_sideband_is_asked_for_by_a_whole_capability() {
        let with = |caps: &str| {
            let mut b = cmd_line(Z40, A40, "refs/heads/a", Some(caps));
            b.extend_from_slice(b"0000");
            b
        };
        let side = |b: &[u8]| wants_sideband(Some(RECEIVE_PACK_REQUEST), None, b, false);
        assert!(side(&with("report-status side-band-64k agent=git/2")));
        assert!(side(&with("side-band")));
        assert!(side(&with("report-status-v2 side-band quiet")));
        assert!(!side(&with("report-status")));
        assert!(!side(&with("side-band-128k")));
        assert!(!side(&with("x-side-band-64k")));
        assert!(!side(&with("agent=side-band-64k")));
        // no capabilities, no list, a second command's capabilities, a list that is not read
        let mut none = cmd_line(Z40, A40, "refs/heads/a", None);
        none.extend_from_slice(b"0000");
        assert!(!side(&none));
        assert!(!side(b"0000"));
        assert!(!side(&with("side-band-64k")[..20]));
        assert!(!wants_sideband(
            Some("text/plain"),
            None,
            &with("side-band-64k"),
            false
        ));
        let gzipped = gz(&with("report-status side-band-64k"));
        assert!(wants_sideband(
            Some(RECEIVE_PACK_REQUEST),
            Some("gzip"),
            &gzipped,
            false
        ));
        assert!(!wants_sideband(
            Some(RECEIVE_PACK_REQUEST),
            Some("br"),
            &gzipped,
            false
        ));
    }

    #[test]
    fn a_line_that_is_not_a_command_is_unreadable() {
        for line in [&b"hello"[..], b"", b"want 1111", b"push-cert-end\n"] {
            let mut b = pkt(line);
            b.extend_from_slice(b"0000");
            assert_eq!(read(&b), PushUpdates::Unreadable);
        }
        // a trailing newline git's receive-pack would chomp is a control character here
        let mut b = pkt(format!("{Z40} {A40} refs/heads/a\n").as_bytes());
        b.extend_from_slice(b"0000");
        assert_eq!(read(&b), PushUpdates::Unreadable);
    }

    #[test]
    fn a_delete_hidden_among_creates_or_after_a_shallow_is_seen() {
        let mut cmds: Vec<(&str, &str, String)> = (0..60)
            .map(|i| (Z40, A40, format!("refs/heads/b{i}")))
            .collect();
        cmds.push((A40, Z40, "refs/heads/gone".into()));
        let refs: Vec<(&str, &str, &str)> =
            cmds.iter().map(|(a, b, c)| (*a, *b, c.as_str())).collect();
        let b = body(&refs);
        assert!(!read(&b).is_plain());
        assert_eq!(commands(&b).len(), 61);
    }

    #[test]
    fn a_split_body_reads_as_the_whole_one() {
        let b = body(&[(Z40, A40, "refs/heads/a"), (A40, Z40, "refs/heads/b")]);
        // however the buffer was filled, the same bytes read the same
        let mut with_pack = b.clone();
        with_pack.extend_from_slice(&[7u8; 5000]);
        assert_eq!(read(&b), read(&with_pack));
        // the gzip of it, cut anywhere in the pack
        let g = gz(&with_pack);
        for cut in [g.len(), g.len() - 10, g.len() / 2] {
            let r = read_push_updates(
                Some(RECEIVE_PACK_REQUEST),
                Some("gzip"),
                &g[..cut],
                cut < g.len(),
            );
            assert!(r == read(&b) || r == PushUpdates::Unreadable);
        }
    }

    fn name_strategy() -> impl Strategy<Value = String> {
        prop_oneof![
            "[a-z0-9]{1,12}".prop_map(|s| format!("refs/heads/{s}")),
            "[a-z0-9]{1,8}".prop_map(|s| format!("refs/tags/v{s}")),
        ]
    }

    fn id_strategy() -> impl Strategy<Value = String> {
        prop_oneof![Just(Z40.to_owned()), "[0-9a-f]{40}"]
    }

    proptest! {
        #[test]
        fn every_prefix_of_a_valid_body_is_the_same_list_or_unreadable(
            raw in proptest::collection::vec((id_strategy(), id_strategy(), name_strategy()), 0..6),
            pack in proptest::collection::vec(any::<u8>(), 0..64),
        ) {
            let cmds: Vec<(&str, &str, &str)> = raw.iter()
                .filter(|(o, n, _)| !(o == Z40 && n == Z40))
                .map(|(o, n, name)| (o.as_str(), n.as_str(), name.as_str()))
                .collect();
            let mut b = body(&cmds);
            b.extend_from_slice(&pack);
            let full = read_push_updates(Some(RECEIVE_PACK_REQUEST), None, &b, false);
            let PushUpdates::Read { .. } = &full else { panic!("valid body unreadable") };
            let g = gz(&b);
            for cut in 0..=b.len() {
                let r = read_push_updates(Some(RECEIVE_PACK_REQUEST), None, &b[..cut], cut < b.len());
                prop_assert!(r == full || r == PushUpdates::Unreadable);
            }
            for cut in 0..=g.len() {
                let r = read_push_updates(Some(RECEIVE_PACK_REQUEST), Some("gzip"), &g[..cut], cut < g.len());
                prop_assert!(r == full || r == PushUpdates::Unreadable);
            }
        }

        #[test]
        fn arbitrary_bytes_never_panic_and_a_destructive_one_is_never_plain(
            data in proptest::collection::vec(any::<u8>(), 0..200),
        ) {
            let r = read(&data);
            if let PushUpdates::Read { commands } = &r {
                // whatever was read, a delete or a tag update among it is not plain
                let destructive = commands.iter().any(RefCommand::is_destructive);
                prop_assert_eq!(r.is_plain(), !destructive);
            }
        }
    }
}
