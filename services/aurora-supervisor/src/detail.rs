//! (C-1286, D-605) The `detail` events: the whole of a tool call, beside the short `tool.started`
//! and `tool.finished` events, which stay as they are. Every adapter builds them here, so each
//! body is masked and cut the same way, and only here does a body leave the sandbox.

use std::collections::HashSet;

use aurora_core::sanitize;
use aurora_protocol::runner::DETAIL_BODY_MAX;
use serde::Serialize;
use serde_json::Value;

use crate::harness::HarnessEvent;

/// What one `detail` event is a part of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailPart {
    ToolInput,
    ToolOutput,
    /// What a subagent wrote.
    Text,
    /// The task a subagent was given.
    Prompt,
    /// One finished block of thinking.
    Thinking,
}

/// The `data` of a `detail` event. `cut` is the number of bytes left out of `body`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Detail {
    pub part: DetailPart,
    pub call_id: Option<String>,
    pub parent_call_id: Option<String>,
    pub name: Option<String>,
    pub ok: Option<bool>,
    pub body: String,
    pub cut: Option<u64>,
    /// The message a subagent's `text` belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// The places a call's input or output names that can hold other conversations. Read from
    /// the whole text, before the cut; never sent.
    #[serde(skip)]
    folders: Named,
}

/// A folder that may be this conversation's own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Folder {
    /// A turn's inbox.
    Inbox(String),
    /// A harness session, by its reference.
    Session(String),
}

/// What [`folders_named`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Named {
    /// Something that is nobody's own for certain; the search stopped there.
    foreign: bool,
    folders: HashSet<Folder>,
}

impl Named {
    fn foreign() -> Self {
        Self {
            foreign: true,
            folders: HashSet::new(),
        }
    }
}

/// Where the harnesses keep their sessions, under the home every conversation of an agent
/// shares: all but `claude-code`'s, whose paths say which session.
const SESSION_FOLDERS: [&str; 6] = [
    // claude-code
    ".claude/history.jsonl",
    // codex
    ".codex/sessions",
    ".codex/archived_sessions",
    ".codex/shell_snapshots",
    ".codex/history.jsonl",
    // pi, goose, opencode
    ".aurora/harness",
];

/// The files people attached, one folder per turn.
const INBOX: &str = ".aurora/inbox";

/// `claude-code`'s session files: `<root>/<project>/<session>…`.
const CLAUDE_PROJECTS: &str = ".claude/projects";

/// Its scratch files (a background task's output): `/tmp/claude-<uid>/<project>/<session>/…`.
const CLAUDE_TMP: &str = "/tmp/claude-";

/// The most distinct folders one body may name before it is taken to name a foreign one.
const NAMED_MAX: usize = 64;

/// The characters with which a shell names more than one thing, or one it does not say.
const GLOB: [char; 6] = ['*', '?', '[', '{', '$', '`'];

/// What is sent instead of an output that may show another conversation.
const NOT_SHOWN: &str = "[not shown: it can hold other conversations]";

/// Whether the path that goes on at `from` climbs out again (`..`). The path ends at a space or
/// a quote; each one is read once, however many places of it are asked about, in order.
#[derive(Default)]
struct Climbs {
    end: usize,
    last: Option<usize>,
}

impl Climbs {
    fn after(&mut self, raw: &str, from: usize) -> bool {
        if from >= self.end {
            self.end = raw[from..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\''))
                .map_or(raw.len(), |at| from + at);
            self.last = raw[from..self.end].rfind("..").map(|at| from + at);
        }
        self.last.is_some_and(|at| at >= from)
    }
}

/// The name at the start of `s` made of `allowed` characters: `None` when there is none, or when
/// a glob goes on from it.
fn plain_name(s: &str, allowed: fn(char) -> bool) -> Option<&str> {
    let end = s.find(|c| !allowed(c)).unwrap_or(s.len());
    let (name, rest) = s.split_at(end);
    (!name.is_empty() && !rest.starts_with(GLOB)).then_some(name)
}

/// The session of `/<project>/<session>` at the start of `s`, with what follows it.
fn claude_session(s: &str) -> Option<(&str, &str)> {
    let s = s.strip_prefix('/')?;
    let project = plain_name(s, |c| {
        !c.is_whitespace() && !matches!(c, '/' | '"' | '\'' | '\\') && !GLOB.contains(&c)
    })?;
    if matches!(project, "." | "..") {
        return None;
    }
    let s = s[project.len()..].strip_prefix('/')?;
    let session = plain_name(s, |c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))?;
    Some((session, &s[session.len()..]))
}

/// The folders `raw` names that can hold other conversations; it stops at the first that is
/// foreign whoever asks.
fn folders_named(raw: &str) -> Named {
    if SESSION_FOLDERS.iter().any(|f| raw.contains(f)) {
        return Named::foreign();
    }
    let mut named = Named::default();
    for root in [INBOX, CLAUDE_PROJECTS, CLAUDE_TMP] {
        let mut climbs = Climbs::default();
        for (at, _) in raw.match_indices(root) {
            let rest = &raw[at + root.len()..];
            let found = if root == INBOX {
                rest.strip_prefix('/')
                    .and_then(|s| plain_name(s, |c| c.is_ascii_hexdigit() || c == '-'))
                    .map(|turn| (Folder::Inbox(turn.to_owned()), &rest[1 + turn.len()..]))
            } else if root == CLAUDE_PROJECTS {
                claude_session(rest).map(|(s, after)| (Folder::Session(s.to_owned()), after))
            } else {
                // `/tmp/claude-notes` is not the harness's.
                if rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    continue;
                }
                let uid = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                (uid > 0)
                    .then(|| claude_session(&rest[uid..]))
                    .flatten()
                    .map(|(s, after)| (Folder::Session(s.to_owned()), after))
            };
            let Some((folder, after)) = found else {
                return Named::foreign();
            };
            if climbs.after(raw, raw.len() - after.len()) {
                return Named::foreign();
            }
            named.folders.insert(folder);
            if named.folders.len() > NAMED_MAX {
                return Named::foreign();
            }
        }
    }
    named
}

/// Keeps what one turn's calls read out of other conversations from being sent. It names no
/// harness: every detail of every adapter passes through it, a subagent's too.
#[derive(Debug)]
pub struct SharedFolders {
    /// The inbox folders known to be this conversation's: this turn's, and those of the turns
    /// of it that this supervisor delivered.
    inboxes: HashSet<String>,
    /// The harness session of this conversation.
    session: Option<String>,
    /// The calls whose input named another's.
    calls: HashSet<String>,
}

impl SharedFolders {
    pub fn new(turns: impl IntoIterator<Item = uuid::Uuid>, session: Option<String>) -> Self {
        Self {
            inboxes: turns.into_iter().map(|t| t.to_string()).collect(),
            session,
            calls: HashSet::new(),
        }
    }

    /// The harness named its session.
    pub fn session(&mut self, session: &str) {
        self.session = Some(session.to_owned());
    }

    /// Replaces the output of a call whose input or output names a folder that is not this
    /// conversation's.
    pub fn screen(&mut self, d: &mut Detail) {
        let named = d.folders.foreign
            || d.folders.folders.iter().any(|f| match f {
                Folder::Inbox(turn) => !self.inboxes.contains(turn),
                Folder::Session(session) => self.session.as_ref() != Some(session),
            });
        match (d.part, &d.call_id) {
            (DetailPart::ToolInput, Some(call)) if named => {
                self.calls.insert(call.clone());
            }
            (DetailPart::ToolOutput, call)
                if named || call.as_ref().is_some_and(|c| self.calls.contains(c)) =>
            {
                NOT_SHOWN.clone_into(&mut d.body);
                d.cut = None;
            }
            _ => {}
        }
    }
}

/// The longest input read for one body. Longer ones keep both ends of it: masking and the cut
/// to [`DETAIL_BODY_MAX`] only ever keep a fraction of this.
const READ_MAX: usize = 512 * 1024;

/// Masked, then cut: a cut must not halve a credential out of recognition.
fn prepare(raw: &str) -> (String, Option<u64>) {
    if raw.contains('\0') {
        return (format!("[binary, {}]", kib(raw.len())), None);
    }
    let (masked, mut cut) = if raw.len() <= READ_MAX {
        (sanitize::body(raw), 0)
    } else {
        let head = raw.floor_char_boundary(READ_MAX / 2);
        let tail = raw.ceil_char_boundary(raw.len() - READ_MAX / 2);
        let joined = format!(
            "{}\n{}",
            sanitize::body(&raw[..head]),
            sanitize::body(&raw[tail..])
        );
        (joined, (tail - head) as u64)
    };
    let (body, more) = sanitize::cut_body(masked, DETAIL_BODY_MAX);
    cut += more;
    (body, (cut > 0).then_some(cut))
}

/// `48 KB` (never `0 KB`).
pub fn kib(bytes: usize) -> String {
    format!("{} KB", bytes.div_ceil(1024).max(1))
}

/// The text of a tool result's content: a string, or blocks. Text blocks as they are, an image or
/// other binary block as one line that says what it was.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => b
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                Some(kind @ ("image" | "audio" | "resource" | "document")) => {
                    let data = b
                        .pointer("/source/data")
                        .or_else(|| b.get("data"))
                        .or_else(|| b.pointer("/resource/blob"))
                        .and_then(Value::as_str);
                    match data {
                        Some(d) => format!("[{kind}, {}]", kib(d.len() / 4 * 3)),
                        None => format!("[{kind}]"),
                    }
                }
                _ => b
                    .get("text")
                    .and_then(Value::as_str)
                    .map_or_else(|| "[other content]".to_owned(), str::to_owned),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// The input of a call as text: a shell command as it is, anything else as pretty JSON.
pub fn input_text(name: &str, input: &Value) -> String {
    let shell = matches!(name, "Bash" | "bash" | "shell" | "developer__shell");
    match input.get("command").and_then(Value::as_str) {
        Some(command) if shell => command.to_owned(),
        _ => match input {
            Value::Null => String::new(),
            v => serde_json::to_string_pretty(v).unwrap_or_default(),
        },
    }
}

pub fn tool_input(call_id: &str, name: &str, body: &str) -> HarnessEvent {
    let folders = folders_named(body);
    let (body, cut) = prepare(body);
    HarnessEvent::Detail(Box::new(Detail {
        part: DetailPart::ToolInput,
        call_id: Some(call_id.to_owned()),
        parent_call_id: None,
        name: Some(name.to_owned()),
        ok: None,
        body,
        cut,
        message_id: None,
        folders,
    }))
}

/// Text of the subagent that the call `parent` started.
pub fn text(parent: &str, message_id: &str, body: &str) -> HarnessEvent {
    said(DetailPart::Text, parent, Some(message_id), body)
}

/// The task the call `call_id` handed to its subagent: the first thing under that call.
pub fn prompt(call_id: &str, body: &str) -> HarnessEvent {
    said(DetailPart::Prompt, call_id, None, body)
}

fn said(part: DetailPart, parent: &str, message_id: Option<&str>, body: &str) -> HarnessEvent {
    let (body, cut) = prepare(body);
    HarnessEvent::Detail(Box::new(Detail {
        part,
        call_id: None,
        parent_call_id: Some(parent.to_owned()),
        name: None,
        ok: None,
        body,
        cut,
        message_id: message_id.map(str::to_owned),
        folders: Named::default(),
    }))
}

/// One finished block of thinking, the turn's own or (with `parent`) a subagent's.
pub fn thinking(parent: Option<&str>, body: &str) -> HarnessEvent {
    let mut event = said(DetailPart::Thinking, "", None, body);
    if let HarnessEvent::Detail(d) = &mut event {
        d.parent_call_id = parent.map(str::to_owned);
    }
    event
}

/// A subagent's call or result, filed under the call that started the subagent.
pub fn under(mut event: HarnessEvent, parent: &str) -> HarnessEvent {
    if let HarnessEvent::Detail(d) = &mut event {
        d.parent_call_id = Some(parent.to_owned());
    }
    event
}

pub fn tool_output(call_id: &str, ok: bool, body: &str) -> HarnessEvent {
    let folders = folders_named(body);
    let (body, cut) = prepare(body);
    HarnessEvent::Detail(Box::new(Detail {
        part: DetailPart::ToolOutput,
        call_id: Some(call_id.to_owned()),
        parent_call_id: None,
        name: None,
        ok: Some(ok),
        body,
        cut,
        message_id: None,
        folders,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn body_of(e: &HarnessEvent) -> (&str, Option<u64>) {
        let HarnessEvent::Detail(d) = e else {
            panic!("not a detail: {e:?}");
        };
        (&d.body, d.cut)
    }

    /// Looking for folders costs in step with the text, however many of them it names.
    #[test]
    fn folders_are_looked_for_in_step_with_the_text() {
        let cost = |count: usize| {
            let input: String = (0..count)
                .map(|i| format!(".aurora/inbox/{i:08x}/a "))
                .collect();
            (0..3)
                .map(|_| {
                    let at = std::time::Instant::now();
                    std::hint::black_box(folders_named(&input));
                    at.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        let (small, big) = (cost(8_000), cost(32_000));
        assert!(
            big < small * 8 + std::time::Duration::from_millis(60),
            "{small:?} then {big:?}"
        );
    }

    /// A finished thinking block is one detail, beside the unchanged delta; a block with nothing
    /// to read (empty, signed only, redacted) sends none. goose and opencode report no thinking.
    #[test]
    fn a_finished_thinking_block_is_one_detail() {
        use crate::adapters::{claude_code, codex, pi};
        let said = |events: Vec<HarnessEvent>| -> Vec<(Option<String>, String)> {
            events
                .into_iter()
                .filter_map(|e| match e {
                    HarnessEvent::Detail(d) if d.part == DetailPart::Thinking => {
                        Some((d.parent_call_id, d.body))
                    }
                    _ => None,
                })
                .collect()
        };
        let blocks = json!([
            {"type":"thinking","thinking":"first\nthen token=s3cr3t-value","signature":"x"},
            {"type":"thinking","thinking":"","signature":"x"},
            {"type":"redacted_thinking","data":"ZZZ"},
            {"type":"thinking","thinking":"hidden","redacted":true},
        ]);
        let mut claude = claude_code::stream::StreamMapper::new();
        let line = |parent: Value| {
            json!({"type":"assistant","parent_tool_use_id":parent,
                "message":{"id":"m","content":[blocks[0], blocks[1], blocks[2]]}})
            .to_string()
        };
        let main = claude.map_line(&line(Value::Null)).events;
        assert!(
            main.iter()
                .any(|e| matches!(e, HarnessEvent::ThinkingDelta { .. })),
            "the delta still goes: {main:?}"
        );
        for (events, parent) in [
            (main, None),
            (claude.map_line(&line(json!("t9"))).events, Some("t9")),
        ] {
            let got = said(events);
            assert_eq!(got.len(), 1, "{got:?}");
            assert_eq!(got[0].0.as_deref(), parent);
            assert!(got[0].1.starts_with("first\nthen token="), "{got:?}");
            assert!(!got[0].1.contains("s3cr3t"), "{got:?}");
        }
        let mut pi_m = pi::stream::StreamMapper::new(Default::default());
        let end = json!({"type":"message_end","message":{"role":"assistant",
            "content":[blocks[0], blocks[1], blocks[3]]}});
        assert_eq!(said(pi_m.map_line(&end.to_string()).events).len(), 1);
        let mut codex_m = codex::stream::StreamMapper::new();
        let item = json!({"type":"item.completed","item":{"id":"r","type":"reasoning",
            "text":"summary"}});
        assert_eq!(
            said(codex_m.map_line(&item.to_string()).events),
            [(None, "summary".to_owned())]
        );
    }

    /// One tool call with `cmd` and `out` through every adapter's real mapper.
    fn every_adapter(cmd: &str, out: &str) -> [(&'static str, Vec<HarnessEvent>); 5] {
        use crate::adapters::{claude_code, codex, goose, opencode, pi};
        let (c, o) = (json!(cmd), json!(out));
        let claude = vec![
            json!({"type":"assistant","message":{"id":"m","content":[{"type":"tool_use",
                "id":"t1","name":"Bash","input":{"command":c}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1",
                "content":o}]}}),
        ];
        let codex = vec![json!({"type":"item.completed","item":{"id":"t1",
            "type":"command_execution","command":c,"aggregated_output":o,"exit_code":0,
            "status":"completed"}})];
        let pi = vec![
            json!({"type":"tool_execution_start","toolCallId":"t1","toolName":"bash",
                "args":{"command":c}}),
            json!({"type":"tool_execution_end","toolCallId":"t1","toolName":"bash",
                "result":{"content":[{"type":"text","text":o}]},"isError":false}),
        ];
        let goose = vec![
            json!({"type":"message","message":{"id":"m1","role":"assistant","content":[{
                "type":"toolRequest","id":"t1","toolCall":{"status":"success",
                "value":{"name":"shell","arguments":{"command":c}}}}]}}),
            json!({"type":"message","message":{"id":"m2","role":"user","content":[{
                "type":"toolResponse","id":"t1","toolResult":{"status":"success",
                "value":{"content":[{"type":"text","text":o}]}}}]}}),
        ];
        let opencode = vec![
            json!({"type":"tool_use","sessionID":"ses_a","part":{"type":"tool",
            "tool":"bash","callID":"t1","state":{"status":"completed","input":{"command":c},
            "output":o}}}),
        ];
        let mut claude_m = claude_code::stream::StreamMapper::new();
        let mut codex_m = codex::stream::StreamMapper::new();
        let mut pi_m = pi::stream::StreamMapper::new(Default::default());
        let mut goose_m = goose::stream::StreamMapper::new("m1");
        let mut opencode_m = opencode::stream::StreamMapper::new("m1", None);
        let run = |lines: &[Value], f: &mut dyn FnMut(&str) -> Vec<HarnessEvent>| {
            lines
                .iter()
                .flat_map(|l| f(&l.to_string()))
                .collect::<Vec<_>>()
        };
        [
            (
                "claude-code",
                run(&claude, &mut |l| claude_m.map_line(l).events),
            ),
            ("codex", run(&codex, &mut |l| codex_m.map_line(l).events)),
            ("pi", run(&pi, &mut |l| pi_m.map_line(l).events)),
            ("goose", run(&goose, &mut |l| goose_m.map_line(l).events)),
            (
                "opencode",
                run(&opencode, &mut |l| opencode_m.map_line(l).events),
            ),
        ]
    }

    /// Every adapter: an input and an output over the 120 characters of a summary reach `detail`
    /// whole, and `tool.started`/`tool.finished` stay as short as before.
    #[test]
    fn every_adapter_sends_the_whole_input_and_output() {
        let cmd = format!("echo {}", "a".repeat(400));
        let out = format!("first line\n{}", "b".repeat(400));
        let all = every_adapter(&cmd, &out);
        for (harness, events) in all {
            let body = |part: DetailPart| {
                events.iter().find_map(|e| match e {
                    HarnessEvent::Detail(d) if d.part == part => Some(d.body.clone()),
                    _ => None,
                })
            };
            assert_eq!(
                body(DetailPart::ToolInput).as_deref(),
                Some(&*cmd),
                "{harness}"
            );
            assert_eq!(
                body(DetailPart::ToolOutput).as_deref(),
                Some(&*out),
                "{harness}"
            );
            let short = events.iter().all(|e| match e {
                HarnessEvent::ToolStarted { summary, .. } => summary.chars().count() < 140,
                HarnessEvent::ToolFinished { summary, .. } => {
                    summary.as_ref().is_some_and(|s| s.chars().count() < 140)
                }
                _ => true,
            });
            assert!(short, "{harness}: {events:?}");
        }
    }

    /// (FIX-393) The one-line summary of every adapter masks a credential before it cuts, so
    /// the 120-character cut cannot leave a part of it; other text stays byte for byte.
    #[test]
    fn every_adapter_masks_a_credential_before_it_cuts_the_summary() {
        let summaries = |events: &[HarnessEvent]| -> Vec<String> {
            events
                .iter()
                .filter_map(|e| match e {
                    HarnessEvent::ToolStarted { summary, .. } => Some(summary.clone()),
                    HarnessEvent::ToolFinished { summary, .. } => summary.clone(),
                    _ => None,
                })
                .collect()
        };
        // The cut at 120 falls inside the password, before the `@` that marks it as one.
        let url = format!(
            "{} https://bob:{}@git.example/x",
            "a".repeat(85),
            "hunter2".repeat(6)
        );
        for (cmd, out) in [
            (url.as_str(), url.as_str()),
            ("login password=abc now", "password=abc"),
        ] {
            for (harness, events) in every_adapter(cmd, out) {
                let got = summaries(&events);
                assert!(!got.is_empty(), "{harness}: {events:?}");
                for s in got {
                    assert!(
                        !s.contains("hunter") && !s.contains("abc"),
                        "{harness}: {s}"
                    );
                }
            }
        }
        for harmless in [
            "git show 3f2a9c1b7d4e8f0a1b2c3d4e5f60718293a4b5c6",
            "cat /srv/app/550e8400-e29b-41d4-a716-446655440000/config.toml",
            "echo OPS-123 claude-sonnet-4-5-20250929  two  spaces",
            "grep -rn key src/keys.rs token_count",
        ] {
            for (harness, events) in every_adapter(harmless, harmless) {
                for s in summaries(&events) {
                    assert!(s.ends_with(harmless), "{harness}: {s}");
                }
            }
        }
    }

    #[test]
    fn a_body_is_masked_before_it_is_cut() {
        // The token sits where the cut falls: cut first, its front half would survive.
        let token = format!("aub_{}", "s".repeat(200));
        let raw = format!(
            "{}\ntoken={token}\n{}",
            "x ".repeat(24_600),
            "y ".repeat(40_000)
        );
        let e = tool_output("t", true, &raw);
        let (body, cut) = body_of(&e);
        assert!(!body.contains("sssss"), "a part of the token is left");
        assert!(cut.is_some());
        assert!(sanitize::json_len(body) <= DETAIL_BODY_MAX);
    }

    #[test]
    fn a_very_long_input_keeps_both_ends_and_says_how_much_is_gone() {
        let raw = format!("BEGIN{}END", "é".repeat(600_000));
        let e = tool_output("t", true, &raw);
        let (body, cut) = body_of(&e);
        assert!(body.starts_with("BEGIN") && body.ends_with("END"));
        assert!(cut.unwrap() > 1_000_000);
    }

    #[test]
    fn binary_and_image_content_becomes_a_line() {
        let e = tool_output("t", true, "a\0b");
        assert_eq!(body_of(&e), ("[binary, 1 KB]", None));
        let blocks = json!([{"type": "text", "text": "see"},
            {"type": "image", "source": {"type": "base64", "data": "A".repeat(65_536)}}]);
        assert_eq!(content_text(&blocks), "see\n[image, 48 KB]");
    }

    #[test]
    fn a_shell_command_is_text_and_other_input_is_pretty_json() {
        let cmd = json!({"command": "ls -l\npwd", "description": "d"});
        assert_eq!(input_text("Bash", &cmd), "ls -l\npwd");
        assert!(input_text("mcp__aurora__x", &cmd).contains("\"description\": \"d\""));
    }

    #[test]
    fn the_wire_form_is_kind_detail_without_empty_fields() {
        let w = tool_input("c1", "Read", "{}").to_wire().unwrap();
        assert_eq!(w.kind.as_str(), "detail");
        assert_eq!(
            Value::Object(w.data),
            json!({"part": "tool_input", "call_id": "c1", "name": "Read", "body": "{}"})
        );
    }
}
