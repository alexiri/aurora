//! SEC-177: an agent's GitLab comment can't act and can't ping a crowd (docs/26 §Rendering).

use std::collections::BTreeSet;

use aurora_channels::{Block, Card, Content, Field};
use aurora_connector_gitlab::render::{Lookups, compose, is_safe, render_text};

const Z: char = '\u{200B}';

/// GitLab's quick actions (docs.gitlab.com/user/project/quick_actions, read 2026-11-28).
const QUICK_ACTIONS: &[&str] = &[
    "add_child",
    "add_contacts",
    "add_email",
    "approve",
    "assign",
    "assign_reviewer",
    "award",
    "board_move",
    "cc",
    "child_of",
    "clear_health_status",
    "clear_weight",
    "clone",
    "close",
    "confidential",
    "copy_metadata",
    "create_merge_request",
    "done",
    "draft",
    "due",
    "duplicate",
    "epic",
    "estimate",
    "estimate_time",
    "health_status",
    "iteration",
    "label",
    "link",
    "lock",
    "merge",
    "milestone",
    "move",
    "page",
    "parent_epic",
    "promote",
    "promote_to",
    "promote_to_incident",
    "publish",
    "react",
    "ready",
    "reassign",
    "reassign_reviewer",
    "rebase",
    "relabel",
    "relate",
    "remove_child",
    "remove_contacts",
    "remove_due_date",
    "remove_email",
    "remove_epic",
    "remove_estimate",
    "remove_iteration",
    "remove_milestone",
    "remove_parent",
    "remove_parent_epic",
    "remove_reviewer",
    "remove_time_spent",
    "remove_zoom",
    "reopen",
    "request_review",
    "set_parent",
    "severity",
    "ship",
    "shrug",
    "spend",
    "spent",
    "status",
    "submit_review",
    "subscribe",
    "tableflip",
    "tag",
    "target_branch",
    "title",
    "todo",
    "type",
    "unapprove",
    "unassign",
    "unassign_reviewer",
    "unblock",
    "unlabel",
    "unlink",
    "unlock",
    "unsubscribe",
    "weight",
    "zoom",
    "block",
];

fn lk() -> Lookups {
    Lookups::default()
}

/// Whether `line` could be read by GitLab as a command: after blanks and Markdown container
/// markers, `/` then a letter, with nothing invisible in between.
fn runnable(line: &str) -> bool {
    let mut s = line.trim_start_matches([' ', '\t']);
    loop {
        let before = s;
        s = s
            .trim_start_matches(['>', '|', '#'])
            .trim_start_matches([' ', '\t']);
        for marker in ["- [ ] ", "- [x] ", "- ", "* ", "+ ", "1. ", "12) "] {
            if let Some(r) = s.strip_prefix(marker) {
                s = r.trim_start_matches([' ', '\t']);
            }
        }
        if s == before {
            break;
        }
    }
    s.strip_prefix('/')
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_ascii_alphabetic())
}

fn assert_inert(input: &str) {
    let out = render_text(input, &lk());
    for line in out.split(['\n', '\r']) {
        assert!(
            !runnable(line),
            "runnable line {line:?} from {input:?} in {out:?}"
        );
    }
}

#[test]
fn every_quick_action_is_inert_at_a_line_start_and_behind_markers() {
    for cmd in QUICK_ACTIONS {
        for prefix in [
            "", "  ", "\t", "- ", "* ", "+ ", "1. ", "12) ", "- [ ] ", "> ", "> > ", ">", "| ",
            "# ", "  - ",
        ] {
            let input = format!("hello\n\n{prefix}/{cmd} @bob\n\ndone");
            assert_inert(&input);
            let out = render_text(&input, &lk());
            assert!(out.contains(cmd), "content kept: {out:?}");
        }
        assert_inert(&format!("/{cmd}"));
        assert_inert(&format!("/{}", cmd.to_uppercase()));
        assert_inert(&format!("text\r\n/{cmd}\r\nmore"));
        assert_inert(&format!("text\r/{cmd}"));
    }
}

#[test]
fn zero_width_and_future_commands_are_inert() {
    for input in [
        "\u{200B}/close",
        "\u{200B}\u{200B}/merge",
        "\u{FEFF}/close",
        "\u{2060}/close",
        "\u{00A0}/close",
        "/\u{200B}close",
        "/some_command_gitlab_adds_later now",
        "/MeRgE",
        "<!--\n/close\n-->",
        "<details>\n/merge\n</details>",
        "```\nnot closed\n/close",
        "````\n```\n````\n/close",
        "````\nx\n```\n/close\n````",
        "~~~\n/close\n~~~",
        "`a\n/close\nb`",
        "    /close",
        "> ```\n> x\n> ```\n/close",
        "- ```\n  x\n  ```\n/merge",
        "```\nx\n``` trailing\n/close",
    ] {
        let out = render_text(input, &lk());
        for line in out.split(['\n', '\r']) {
            let visible: String = line
                .chars()
                .filter(|c| !matches!(*c, '\u{FEFF}' | '\u{2060}' | '\u{00A0}'))
                .collect();
            assert!(
                !runnable(&visible),
                "runnable line {line:?} from {input:?} in {out:?}"
            );
        }
    }
}

/// GitLab's HTML parser reads `&#32`, `&nbsp` or `&amp` without a `;`, so in raw HTML and math
/// what stands before an `@` may be a space or a sign once rendered: every `@` there is broken.
#[test]
fn every_at_in_raw_html_and_math_is_broken() {
    let mut allowed = lk();
    allowed.allowed.insert("ann".to_owned());
    for input in [
        "<div>\n&#32@all\n</div>",
        "<div>&nbsp@all</div>",
        "<p>&amp@group</p>",
        "<div>x&#32@ann</div>",
        "a <span title=\"&#32@all\">b</span>",
        "<div>&#32&#64all</div>",
        "a <i title=\"&nbsp&#64group\">b</i>",
        "$&#32@all$",
        "$$\n&amp@group\n$$",
        "$x&#32@ann$",
    ] {
        let out = render_text(input, &allowed);
        assert!(!out.contains("&#64"), "{input:?} -> {out:?}");
        for (i, _) in out.match_indices('@') {
            assert!(out[i + 1..].starts_with(Z), "{input:?} -> {out:?}");
        }
    }
    // An address in ordinary text stays as it is.
    assert_eq!(
        render_text("mail a@example.org", &allowed),
        "mail a@example.org"
    );
}

/// An invisible character after a name may be dropped on the way, joining what follows to it.
#[test]
fn an_invisible_character_after_a_name_keeps_it_from_being_allowed() {
    let mut allowed = lk();
    allowed.allowed.insert("ann".to_owned());
    for hidden in ['\u{200B}', '\u{2060}', '\u{00AD}', '\u{200D}', '\u{FEFF}'] {
        let out = render_text(&format!("hi @ann{hidden}team"), &allowed);
        assert_eq!(out, format!("hi @{Z}ann{hidden}team"), "{:?}", hidden);
    }
    assert_eq!(render_text("hi @ann team", &allowed), "hi @ann team");
}

/// The slash written as an escape or an entity is a slash once rendered.
#[test]
fn a_slash_written_another_way_is_inert_too() {
    for spelled in [
        r"\/close",
        "&#47;close",
        "&#047;close",
        "&#x2F;merge",
        "&#x002f;merge",
        "&sol;close",
    ] {
        for prefix in ["", "text\n\n", "text\n", "> ", "- "] {
            let input = format!("{prefix}{spelled}");
            let out = render_text(&input, &lk());
            let expected = format!("{prefix}{Z}{spelled}");
            assert_eq!(out, expected, "{input:?}");
        }
    }
    for untouched in [
        "a &#47;close",
        "&amp;close",
        "&#48;close",
        r"\\ text",
        "&sol; x",
    ] {
        assert_eq!(render_text(untouched, &lk()), untouched);
    }
}

#[test]
fn the_escape_is_a_zero_width_space_before_the_slash() {
    assert_eq!(render_text("/close", &lk()), format!("{Z}/close"));
    assert_eq!(render_text("> /merge", &lk()), format!("> {Z}/merge"));
    assert_eq!(
        render_text("| /merge | x |", &lk()),
        format!("| {Z}/merge | x |")
    );
}

#[test]
fn a_closed_backtick_fence_and_code_spans_are_unchanged() {
    for input in [
        "```\n/close\n/merge\n@all\n```",
        "```sh\n/usr/bin/env bash\n@here\n```\n",
        "before\n\n```\n/close\n```\n\nafter",
        "use `/close` or `@all` here",
        "`/close` first",
    ] {
        assert_eq!(render_text(input, &lk()), input, "{input:?}");
    }
}

#[test]
fn a_path_or_a_slash_that_is_not_a_command_stays() {
    for input in [
        "a /close inside a line",
        "// comment",
        "/ close",
        "/1",
        "http: /x",
    ] {
        assert_eq!(render_text(input, &lk()), input);
    }
}

#[test]
fn mass_mentions_and_groups_are_defused() {
    let mut allowed = BTreeSet::new();
    allowed.insert("ann".to_owned());
    // Even a lookup that says "all" is a user cannot make @all live.
    allowed.insert("all".to_owned());
    let l = Lookups { allowed, ..lk() };
    for input in [
        "@all",
        "@ALL please",
        "**@all**",
        "> @here",
        "- @channel",
        "| @all | x |",
        "# @all",
        "[@all](https://gitlab.example.org/x)",
        "@group",
        "@group/subgroup look",
        "@nobody.",
        "(@all)",
        "foo-@all",
        "\\@all",
        "&#64;all",
        "&#x40;group/sub",
        "&commat;all",
        // (measured on GitLab CE 19.5.9: the entity spellings of `@` notify a group)
        "&#0064;acme",
        "&#X040;acme",
        "&#64;acme",
        "`x` and `y @all",
        "$$\n@all\n$$",
        "$x @all y$",
        "<div>\n@all\n</div>",
        "<b>@all</b>",
    ] {
        let out = render_text(input, &l);
        assert!(!live_mention(&out), "{input:?} -> {out:?}");
    }
    assert_eq!(render_text("hi @ann, thanks", &l), "hi @ann, thanks");
    assert_eq!(render_text("hi @Ann.", &l), "hi @Ann.");
    assert_eq!(
        render_text("mail x@all.example.org", &l),
        "mail x@all.example.org"
    );
}

/// A `@name` outside code, preceded by something that lets GitLab read it as a mention, that is
/// not the allowed user.
fn live_mention(out: &str) -> bool {
    let decoded = out
        .replace("&#64;", "@")
        .replace("&#x40;", "@")
        .replace("&commat;", "@");
    let mut text = String::new();
    for (e, _) in pulldown_cmark::Parser::new_ext(
        &decoded,
        pulldown_cmark::Options::ENABLE_TABLES | pulldown_cmark::Options::ENABLE_MATH,
    )
    .into_offset_iter()
    {
        match e {
            pulldown_cmark::Event::Text(t)
            | pulldown_cmark::Event::InlineMath(t)
            | pulldown_cmark::Event::DisplayMath(t)
            | pulldown_cmark::Event::InlineHtml(t)
            | pulldown_cmark::Event::Html(t) => text.push_str(&t),
            pulldown_cmark::Event::Code(_) => text.push_str(" code "),
            _ => text.push(' '),
        }
    }
    let chars: Vec<char> = text.chars().collect();
    (0..chars.len()).any(|i| {
        chars[i] == '@'
            && (i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_'))
            && chars
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            && !text[text.char_indices().nth(i).map_or(0, |(b, _)| b)..]
                .to_ascii_lowercase()
                .starts_with("@ann")
    })
}

#[test]
fn neutral_tokens_become_gitlab_names_and_here_never_pings() {
    let mut l = lk();
    l.users.insert("7".into(), "ann".into());
    l.users.insert("8".into(), "rex-bot".into());
    l.spaces.insert("3".into(), "group/project".into());
    l.allowed.insert("ann".into());
    l.allowed.insert("rex-bot".into());
    assert_eq!(
        render_text("<@user:7> and <@bot:8> in <#space:3>", &l),
        "@ann and @rex-bot in group/project"
    );
    let out = render_text("<@here> now", &l);
    assert!(out.contains("`@here`"), "{out}");
    assert_eq!(
        render_text("<@user:99> <#space:99>", &l),
        "[unknown user] [unknown project]"
    );
}

/// Every construct of 13 §4.3 is native in GitLab: byte for byte.
#[test]
fn native_constructs_pass_through_byte_for_byte() {
    for input in [
        "# H1\n\n## H2\n\n**bold** _em_ ~~gone~~ `code`",
        "> quote\n\n---\n\n1. one\n2. two\n   - nested",
        "- [ ] open\n- [x] done",
        "| a | b |\n|:--|--:|\n| 1 | **2** |",
        "```rust\nfn main() {}\n```",
        "text[^1]\n\n[^1]: note",
        "$`a^2`$ and\n\n```math\nx\n```",
        "$$\nx^2\n$$",
        "```mermaid\ngraph TD;\nA-->B;\n```",
        "> [!NOTE]\n> read this",
        "<details><summary>More</summary>\n\nbody\n\n</details>",
        "H<sub>2</sub>O <kbd>x</kbd><br>",
        "[link](https://example.org/a) and <mailto:a@example.org>",
        "issue #12, !34 and group/project#5",
        ":smile: ok",
    ] {
        assert_eq!(render_text(input, &lk()), input, "{input:?}");
    }
}

#[test]
fn a_gitlab_include_directive_is_inert() {
    let out = render_text("::include{file=https://attacker.example/x}", &lk());
    assert!(out.starts_with(Z), "{out:?}");
}

#[test]
fn the_output_is_rechecked() {
    for input in [
        "![x](https://attacker.example/p.png)",
        "[x](javascript:alert(1))",
        "<img src=\"https://attacker.example/p.png\">",
        "<a href=\"javascript:alert(1)\">x</a>",
        "[https://cern.ch](https://attacker.example)",
    ] {
        assert!(!is_safe(input), "{input}");
        let out = render_text(input, &lk());
        assert!(is_safe(&out), "{input} -> {out}");
        assert!(!out.contains("!["), "{out}");
    }
    assert!(is_safe("[a](https://example.org) `![x](y)`"));
}

#[test]
fn a_card_is_markdown_without_buttons_or_tokens() {
    let content = Content {
        text: None,
        card: Some(Card {
            blocks: vec![
                Block::Header {
                    text: "Approval needed".into(),
                },
                Block::Fields {
                    pairs: vec![Field {
                        label: "Rule".into(),
                        value: "/close @all".into(),
                    }],
                },
                Block::Context {
                    text: "expires soon".into(),
                },
                Block::Link {
                    label: "Open Aurora".into(),
                    url: "https://aurora.example.org/a".into(),
                },
                Block::Buttons {
                    items: vec![aurora_channels::ButtonItem {
                        label: "Approve".into(),
                        style: Default::default(),
                        token: "SECRET-ACTION-TOKEN".into(),
                    }],
                },
            ],
        }),
        narration: None,
    };
    let out = render_text(&compose(&content), &lk());
    assert!(out.contains("**Approval needed**"), "{out}");
    assert!(
        out.contains("[Open Aurora](https://aurora.example.org/a)"),
        "{out}"
    );
    assert!(!out.contains("SECRET-ACTION-TOKEN"), "{out}");
    assert!(!out.contains("Approve\n") && !live_mention(&out), "{out}");
}

/// Every name `out` would notify, read as GitLab renders it: backslash escapes and entities
/// decoded and the text pieces they split joined (in raw HTML too), code left out, emphasis and
/// other markup separating.
fn notified(out: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut view = String::new();
    let mut code = false;
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_MATH
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM;
    for e in Parser::new_ext(out, options) {
        match e {
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Text(t) if !code => view.push_str(&t),
            Event::InlineMath(t) | Event::DisplayMath(t) => view.push_str(&t),
            // An HTML parser decodes numeric references, with or without the `;`.
            Event::Html(t) | Event::InlineHtml(t) => {
                let mut h = t.to_string();
                for (from, to) in [
                    ("&#64;", "@"),
                    ("&#64", "@"),
                    ("&#x40;", "@"),
                    ("&commat;", "@"),
                    ("&#45;", "-"),
                    ("&hyphen;", "-"),
                ] {
                    h = h.replace(from, to);
                }
                view.push_str(&h);
            }
            _ => view.push(' '),
        }
    }
    let chars: Vec<char> = view.chars().collect();
    let mut found = Vec::new();
    for i in 0..chars.len() {
        if chars[i] != '@'
            || (i > 0 && (chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_'))
        {
            continue;
        }
        let name: String = chars[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/'))
            .collect();
        let name = name.trim_end_matches(['.', '-', '/']);
        if !name.is_empty() {
            found.push(name.to_ascii_lowercase());
        }
    }
    found
}

/// `ann` is the only user; everything longer is a group (`ann-team`, `ann_team`, `ann.team`).
fn only_ann() -> Lookups {
    let mut l = lk();
    l.allowed.insert("ann".into());
    l
}

/// SEC-177: an escape or an entity inside a name must not leave the allowed user's name for the
/// check while GitLab renders a group's.
#[test]
fn an_escape_or_entity_inside_a_name_cannot_reach_a_group() {
    for input in [
        r"@ann\-team",
        r"@ann\_team",
        r"@ann\.team",
        "@ann&#45;team",
        "@ann&#x2D;team",
        "@ann&#95;team",
        "@ann&lowbar;team",
        "@ann&period;team",
        r"hello **@ann\-team**",
        r"| @ann\-team |
|---|
| x |",
        r"[x](https://example.org/@ann\-team) @ann\-team",
        r"$x @ann\-team$",
        "<div>\n@ann&#45;team\n</div>",
        "<div>\n&#64ann-team\n</div>",
        "@ann<!-- -->-team",
        // The name itself begins with an escape or an entity.
        "@&#97;ll",
        r"@\_acme",
        "@&#97;cme",
        // Emphasis written with `_` right before the `@`.
        "_@acme_",
        "__@all__",
        "_@ann-team_",
    ] {
        let out = render_text(input, &only_ann());
        let live: Vec<String> = notified(&out).into_iter().filter(|n| n != "ann").collect();
        assert!(live.is_empty(), "{input:?} -> {out:?} notifies {live:?}");
    }
    // The allowed user, written plainly, stays live.
    assert_eq!(render_text("thanks @ann!", &only_ann()), "thanks @ann!");
    assert_eq!(notified(&render_text("*@ann*", &only_ann())), ["ann"]);
}

/// SEC-177: the plain-text fallback escapes the text, and escaping must not turn a defused or a
/// group name into the allowed user's name followed by more.
#[test]
fn the_plain_text_fallback_cannot_reach_a_group() {
    // The image makes the re-check refuse the whole text.
    let tripped = "![x](https://example.org/p.png)";
    for mention in [
        "@ann-team",
        "@ann_team",
        "@ann.team",
        "@acme",
        "@all",
        "@ann-team/sub",
        "&#64;ann-team",
        // The cleaning of the fallback drops invisible characters: it must not revive these.
        "@\u{200B}all",
        "@\u{2060}acme",
        "@ann\u{00AD}-team",
        "@ac\u{200D}me",
        // Escaping takes the code apart: what was code is text in the fallback.
        "`@all`",
        "`x @ann-team`",
        "\n```\n@acme\n```\n",
        "$`@acme`$",
        "@ann&#45;team",
        r"@ann\-team",
    ] {
        let input = format!("{mention} {tripped}");
        let out = render_text(&input, &only_ann());
        assert!(!out.contains("!["), "the fallback ran: {out:?}");
        let live: Vec<String> = notified(&out).into_iter().filter(|n| n != "ann").collect();
        assert!(live.is_empty(), "{input:?} -> {out:?} notifies {live:?}");
    }
    // A user's whole name survives the fallback.
    let out = render_text(&format!("@ann {tripped}"), &only_ann());
    assert_eq!(notified(&out), ["ann"], "{out:?}");
}
